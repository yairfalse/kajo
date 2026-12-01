#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Use make run to start the native macOS app.");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod actions;
#[cfg(target_os = "linux")]
mod chrome;
#[cfg(target_os = "linux")]
mod palette;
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
mod workspace_navigation;

#[cfg(target_os = "linux")]
mod linux {
    use super::actions::{self, Commands, Run};
    use super::chrome;
    use super::palette;
    use super::plugin_setup;
    use super::plugin_ui;
    use super::return_pane;
    use super::terminal::{Deck, SourceRoute};
    use super::terminal_find::FindBar;
    use super::terminal_settings;
    use super::workspace_navigation::Navigator;
    use gtk::{gio, glib, prelude::*};
    use kajo::attention::{issue_attention_token, AttentionSignal};
    use kajo::commands::Sources;
    use kajo::context;
    use kajo::plugin::{Manifest, PluginCommand};
    use kajo::preferences::Preferences;
    use kajo::repositories::{self, Repository, Source as RepositorySource};
    use kajo::workbench::{preview_file, work_sessions, ToolView, WorkSessions};
    use kajo::{
        agent_context, inspect, resolve_worktree, transport::Server, worktree_changes,
        AgentContext, AgentTool, Error, JsonNode, Locations, Request, Result, Selection, ViewData,
        Workspace,
    };
    use std::{
        cell::{Cell, RefCell},
        io::{Read, Write},
        os::{
            fd::AsRawFd,
            unix::{fs::OpenOptionsExt, net::UnixStream},
        },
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

    #[derive(Default)]
    struct State {
        workspace: Workspace,
        path: Option<PathBuf>,
    }

    impl State {
        fn save(&mut self, next: Workspace) -> Result<()> {
            let path = self
                .path
                .as_ref()
                .ok_or_else(|| Error::new("Workspace is not available."))?;
            next.save(path)?;
            self.workspace = next;
            Ok(())
        }
    }

    type PublicationAck = mpsc::Sender<(Option<SourceRoute>, ViewData)>;

    enum Event {
        Ready(PathBuf, Workspace),
        Attention(AttentionSignal, String, mpsc::Sender<Result<SourceRoute>>),
        Present(ViewData, Option<String>, Option<PublicationAck>),
        Worktree(String, Result<String>),
        Status(String),
    }

    #[derive(Clone)]
    struct EventSender {
        queue: mpsc::SyncSender<Event>,
        wake: Option<Arc<UnixStream>>,
    }

    impl EventSender {
        fn send(&self, event: Event) -> Result<()> {
            self.queue
                .send(event)
                .map_err(|_| Error::new("Kajo is closing."))?;
            if let Some(wake) = &self.wake {
                // One byte per enqueued event; the queue bounds pending writes.
                (&**wake).write_all(&[1])?;
            }
            Ok(())
        }
    }

    fn safe(text: &str) -> String {
        text.replace('\0', "�")
    }

    /// Install the theme-derived chrome for this window's display.
    fn style_window(
        window: &gtk::ApplicationWindow,
        preferences: &Preferences,
    ) -> Rc<chrome::Look> {
        let look = chrome::Look::install(&gtk::prelude::WidgetExt::display(window));
        look.apply(preferences);
        window.add_css_class("kajo-window");
        Rc::new(look)
    }

    /// When a tab is split, a 2px focus bar marks the active pane. The bar is
    /// an overlay, so it never changes a terminal's grid.
    fn mark_active_pane(surface: &gtk::Overlay, deck: &Deck) -> Rc<dyn Fn()> {
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        bar.add_css_class("kajo-pane-focus");
        bar.set_can_target(false);
        bar.set_visible(false);
        surface.add_overlay(&bar);
        let split_active = {
            let deck = deck.clone();
            move || {
                let terminal = deck.active()?;
                let page = terminal.parent().and_downcast::<gtk::Paned>()?;
                (page.start_child().is_some() && page.end_child().is_some()).then_some(terminal)
            }
        };
        surface.connect_get_child_position({
            let (bar, split_active) = (bar.downgrade(), split_active.clone());
            move |overlay, child| {
                if bar
                    .upgrade()
                    .as_ref()
                    .map(|bar| bar.upcast_ref::<gtk::Widget>())
                    != Some(child)
                {
                    return None;
                }
                let bounds = split_active()?.compute_bounds(overlay)?;
                Some(gtk::gdk::Rectangle::new(
                    bounds.x().round() as i32,
                    bounds.y().round() as i32,
                    bounds.width().round() as i32,
                    2,
                ))
            }
        });
        let refresh: Rc<dyn Fn()> = Rc::new({
            let (bar, overlay) = (bar.downgrade(), surface.downgrade());
            move || {
                if let (Some(bar), Some(overlay)) = (bar.upgrade(), overlay.upgrade()) {
                    bar.set_visible(split_active().is_some());
                    overlay.queue_allocate();
                }
            }
        });
        deck.widget.connect_page_added({
            let refresh = refresh.clone();
            move |_, page, _| {
                if let Some(page) = page.downcast_ref::<gtk::Paned>() {
                    for property in ["end-child", "position", "orientation"] {
                        let refresh = refresh.clone();
                        page.connect_notify_local(Some(property), move |_, _| refresh());
                    }
                }
            }
        });
        for signal in ["page-removed", "switch-page"] {
            let refresh = refresh.clone();
            deck.widget.connect_local(signal, true, move |_| {
                let refresh = refresh.clone();
                glib::idle_add_local_once(move || refresh());
                None
            });
        }
        refresh
    }

    /// Created in Kajo's data directory when the keyboard hints are dismissed.
    pub(super) const INTRO_MARKER: &str = "intro-dismissed";

    /// Whether to show the one-line keyboard hints: only for a resolved data
    /// directory, never for an isolated profile (KAJO_DATA_DIR, which tests
    /// and probes use), and never again after "Got it".
    pub(super) fn intro_wanted(data: Option<&Path>, isolated: bool) -> bool {
        !isolated
            && data.is_some_and(|data| std::fs::symlink_metadata(data.join(INTRO_MARKER)).is_err())
    }

    /// A line of keyboard hints under the shell. A status message takes its
    /// place while one is shown; "Got it" hides it for good.
    pub(super) fn intro_line(
        data: &Path,
        wanted: bool,
        status: &gtk::Label,
        focus: impl Fn() + 'static,
    ) -> gtk::Box {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        line.add_css_class("kajo-intro");
        line.update_property(&[gtk::accessible::Property::Label("Keyboard hints")]);
        let settings = gtk::Label::new(Some("settings in the palette"));
        settings.set_hexpand(true);
        settings.set_xalign(0.0);
        line.append(&settings);
        let got_it = gtk::Button::with_label("Got it");
        got_it.set_focus_on_click(false);
        got_it.set_tooltip_text(Some(
            "Hide these hints. The command palette lists everything.",
        ));
        line.append(&got_it);
        let wanted = Rc::new(Cell::new(wanted));
        let update = {
            let (line, wanted) = (line.downgrade(), wanted.clone());
            move |status: &gtk::Label| {
                if let Some(line) = line.upgrade() {
                    line.set_visible(wanted.get() && status.label().is_empty());
                }
            }
        };
        update(status);
        status.connect_label_notify(update.clone());
        got_it.connect_clicked({
            let (data, status) = (data.to_owned(), status.downgrade());
            move |_| {
                wanted.set(false);
                let remembered = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(data.join(INTRO_MARKER));
                if let Some(status) = status.upgrade() {
                    if let Err(error) = remembered {
                        status.set_text(&safe(&format!(
                            "The hints are hidden for now; Kajo could not remember that: {error}"
                        )));
                    }
                    update(&status);
                }
                focus();
            }
        });
        line
    }

    /// The commands the keyboard hints name, by registry ID.
    const INTRO_COMMANDS: [(&str, &str); 3] = [
        ("builtin.new-shell", "new tab"),
        ("builtin.split-terminal", "split"),
        ("builtin.find-in-terminal", "find"),
    ];

    /// The hints' keys as the registry gives them now: the palette's own
    /// chord, then each hinted command that still has a key.
    pub(super) fn intro_hints(commands: &Commands) -> Vec<(String, &'static str)> {
        std::iter::once((actions::palette_label(), "commands"))
            .chain(
                INTRO_COMMANDS
                    .iter()
                    .filter_map(|(id, what)| Some((commands.label(id)?, *what))),
            )
            .collect()
    }

    /// Show `hints` at the start of the keyboard hint line, replacing those
    /// it showed before.
    pub(super) fn intro_keys(line: &gtk::Box, hints: &[(String, &str)]) {
        while let Some(pair) = line
            .first_child()
            .filter(|child| child.has_css_class("kajo-intro-pair"))
        {
            line.remove(&pair);
        }
        for (keys, what) in hints.iter().rev() {
            let pair = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            pair.add_css_class("kajo-intro-pair");
            let key = gtk::Label::new(Some(keys));
            key.add_css_class("kajo-key");
            pair.append(&key);
            pair.append(&gtk::Label::new(Some(what)));
            line.prepend(&pair);
        }
    }

    /// A title bar action that shows the focus bar while its instrument is open.
    #[derive(Clone)]
    struct Instrument {
        button: glib::WeakRef<gtk::Button>,
        open: Rc<Cell<u32>>,
    }

    impl Instrument {
        fn new(button: &gtk::Button) -> Self {
            Self {
                button: button.downgrade(),
                open: Rc::default(),
            }
        }

        fn track(&self, window: &gtk::Window) {
            self.open.set(self.open.get() + 1);
            self.show();
            let instrument = self.clone();
            window.connect_destroy(move |_| {
                instrument.open.set(instrument.open.get().saturating_sub(1));
                instrument.show();
            });
        }

        fn show(&self) {
            if let Some(button) = self.button.upgrade() {
                if self.open.get() > 0 {
                    button.add_css_class("kajo-active");
                } else {
                    button.remove_css_class("kajo-active");
                }
            }
        }
    }

    fn button(label: &str, row: &gtk::Box) -> gtk::Button {
        let button = gtk::Button::with_label(label);
        row.append(&button);
        button
    }

    async fn choose_path(window: &impl IsA<gtk::Window>, folder: bool) -> Option<PathBuf> {
        let (title, action) = if folder {
            (
                "Choose a Local Folder",
                gtk::FileChooserAction::SelectFolder,
            )
        } else {
            ("Preview a File", gtk::FileChooserAction::Open)
        };
        let dialog = gtk::FileChooserNative::new(
            Some(title),
            Some(window),
            action,
            Some("Open"),
            Some("Cancel"),
        );
        let result = if dialog.run_future().await == gtk::ResponseType::Accept {
            dialog.file().and_then(|file| file.path())
        } else {
            None
        };
        dialog.destroy();
        result
    }

    async fn git_context(path: String) -> Result<AgentContext> {
        gio::spawn_blocking(move || agent_context(Path::new(&path)))
            .await
            .map_err(|_| Error::new("Could not verify the worktree."))?
    }

    async fn launch_agent(
        window: &gtk::ApplicationWindow,
        deck: &Deck,
        worktree: String,
        status: &gtk::Label,
    ) -> Result<()> {
        let context = git_context(worktree).await?;
        let dialog = gtk::Dialog::builder()
            .transient_for(window)
            .modal(true)
            .title("Start an agent")
            .default_width(540)
            .build();
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Start", gtk::ResponseType::Accept);
        let form = dialog.content_area();
        form.set_spacing(8);
        form.set_margin_top(12);
        form.set_margin_start(12);
        form.set_margin_end(12);
        form.set_margin_bottom(12);
        let preview = gtk::Label::new(Some(&safe(&format!(
            "Worktree: {}\nBranch: {}",
            context.worktree, context.branch
        ))));
        preview.set_xalign(0.0);
        preview.set_wrap(true);
        preview.set_selectable(true);
        form.append(&preview);
        let tools = gtk::ComboBoxText::new();
        tools.append_text("Codex");
        tools.append_text("Claude Code");
        tools.set_active(Some(0));
        form.append(&tools);
        let note = gtk::Label::new(Some("Enter the task. Toimija will add its current repository session packet when it launches the agent."));
        note.set_xalign(0.0);
        note.set_wrap(true);
        form.append(&note);
        let task = gtk::TextView::new();
        task.set_wrap_mode(gtk::WrapMode::WordChar);
        let scroll = gtk::ScrolledWindow::builder()
            .min_content_height(100)
            .child(&task)
            .build();
        form.append(&scroll);
        let validation = gtk::Label::new(None);
        validation.set_xalign(0.0);
        validation.set_wrap(true);
        form.append(&validation);
        task.grab_focus();
        let launch = loop {
            if dialog.run_future().await != gtk::ResponseType::Accept {
                break None;
            }
            let tool = if tools.active() == Some(1) {
                AgentTool::Claude
            } else {
                AgentTool::Codex
            };
            let text = task.buffer();
            let text = text
                .text(&text.start_iter(), &text.end_iter(), true)
                .to_string();
            match tool.launch_args(&context, &text) {
                Ok(_) => break Some((tool, text)),
                Err(error) => validation.set_text(&safe(&error.to_string())),
            }
        };
        dialog.close();
        if let Some((tool, task)) = launch {
            if git_context(context.worktree.clone()).await? != context {
                return Err(Error::new(
                    "The worktree or branch changed. Review the launch again.",
                ));
            }
            deck.open_agent(window, &context, tool, &task, status)?;
        }
        Ok(())
    }

    fn refresh_projects(project: &gtk::ComboBoxText, state: &State, id: Option<&str>) {
        project.remove_all();
        for item in &state.workspace.projects {
            project.append(Some(&item.id), &safe(&item.name));
        }
        if id.is_none_or(|id| !project.set_active_id(Some(id))) {
            project.set_active(Some(0));
        }
    }

    fn refresh_worktrees(
        repo: &gtk::ComboBoxText,
        state: &State,
        id: Option<&str>,
        selected: Option<&str>,
    ) {
        repo.remove_all();
        if let Some(item) = state
            .workspace
            .projects
            .iter()
            .find(|item| id == Some(item.id.as_str()))
        {
            for path in &item.repositories {
                if !path.contains('\0') {
                    repo.append(Some(path), path);
                }
            }
        }
        if selected.is_none_or(|path| !repo.set_active_id(Some(path))) {
            repo.set_active(Some(0));
        }
    }

    struct Inspector {
        title: gtk::Label,
        stack: gtk::Stack,
        text: gtk::TextView,
        tree: gtk::TreeStore,
        tree_view: gtk::TreeView,
        origin: RefCell<Option<glib::WeakRef<vte::Terminal>>>,
    }

    impl Inspector {
        fn new(layout: &gtk::Box) -> Self {
            let title = gtk::Label::new(Some("No inspection yet"));
            title.set_xalign(0.0);
            title.set_selectable(true);
            layout.append(&title);
            let stack = gtk::Stack::new();
            stack.set_vexpand(true);
            layout.append(&stack);

            let text = gtk::TextView::new();
            text.set_editable(false);
            text.set_monospace(true);
            let scroll = gtk::ScrolledWindow::builder().child(&text).build();
            stack.add_named(&scroll, Some("text"));

            let tree = gtk::TreeStore::new(&[String::static_type(), String::static_type()]);
            let tree_view = gtk::TreeView::with_model(&tree);
            for (index, name) in [(0, "Key"), (1, "Value")] {
                let renderer = gtk::CellRendererText::new();
                let column = gtk::TreeViewColumn::new();
                column.set_title(name);
                column.pack_start(&renderer, true);
                column.add_attribute(&renderer, "text", index);
                tree_view.append_column(&column);
            }
            let scroll = gtk::ScrolledWindow::builder().child(&tree_view).build();
            stack.add_named(&scroll, Some("tree"));
            Self {
                title,
                stack,
                text,
                tree,
                tree_view,
                origin: RefCell::new(None),
            }
        }

        fn present(&self, view: &ViewData, origin: Option<&vte::Terminal>) {
            self.origin
                .replace(origin.map(|terminal| terminal.downgrade()));
            self.title.set_text(&safe(&view.title));
            self.tree.clear();
            self.text.buffer().set_text(&safe(&view.text));
            if let Some(root) = &view.tree {
                self.fill(None, root);
                self.tree_view
                    .expand_row(&gtk::TreePath::from_indices(&[0]), false);
                self.stack.set_visible_child_name("tree");
            } else {
                self.stack.set_visible_child_name("text");
            }
        }

        fn dismiss(&self, panel: &gtk::Box, deck: &Deck) {
            panel.set_visible(false);
            if !self
                .origin
                .take()
                .and_then(|origin| origin.upgrade())
                .is_some_and(|origin| deck.activate(&origin))
            {
                deck.focus();
            }
        }

        fn fill(&self, parent: Option<&gtk::TreeIter>, node: &JsonNode) {
            let key = safe(&node.key);
            let value = safe(&node.value);
            let iter = self
                .tree
                .insert_with_values(parent, None, &[(0, &key), (1, &value)]);
            for child in &node.children {
                self.fill(Some(&iter), child);
            }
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
        let terminal = button(
            actions::builtin("builtin.open-selected-worktree").title,
            &worktrees,
        );
        terminal.set_action_name(Some("win.builtin.open-selected-worktree"));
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

        let back_to_terminal = button(actions::builtin("builtin.back-to-terminal").title, &layout);
        back_to_terminal.set_action_name(Some("win.builtin.back-to-terminal"));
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
        let (deck, panel, controls, find_bar, return_button, pane_bar, palette, intro) = {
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
            let returning = actions::builtin("builtin.return");
            let return_button = action(returning.title, returning.detail);
            return_button.set_action_name(Some("win.builtin.return"));
            let graph = action(
                actions::builtin("builtin.git-graph").title,
                "Loading plugins…",
            );
            graph.set_sensitive(false);
            let commands_button = gtk::Button::new();
            let commands = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            commands.append(&gtk::Label::new(Some("Commands")));
            let palette_key = actions::palette_label();
            let keycap = gtk::Label::new(Some(&palette_key));
            keycap.add_css_class("kajo-keycap");
            keycap.set_valign(gtk::Align::Center);
            commands.append(&keycap);
            commands_button.set_child(Some(&commands));
            commands_button.add_css_class("kajo-action");
            commands_button.set_focus_on_click(false);
            commands_button
                .set_tooltip_text(Some(&format!("Open the command palette ({palette_key})")));
            commands_button.update_property(&[gtk::accessible::Property::Label("Commands")]);
            header.pack_end(&commands_button);
            window.set_titlebar(Some(&header));
            let isolated = std::env::var_os("KAJO_DATA_DIR").is_some();
            let intro = intro_line(&data, intro_wanted(Some(&data), isolated), &status, {
                let deck = deck.clone();
                move || deck.focus()
            });
            root.append(&intro);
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
                [commands_button, plugins, graph],
                find_bar,
                return_button,
                pane_bar,
                palette,
                intro,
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
        let return_instrument = Instrument::new(&return_button);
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
        };
        // What each built-in does on Linux, by registry ID. The registry
        // (kajo::commands) gives each its title, detail, keys and rank.
        let mut builtins: Vec<(&'static str, Run)> = vec![
            ("builtin.new-shell", {
                let (window, deck, status) = (window.downgrade(), deck.clone(), status.clone());
                does(move || {
                    if let Some(window) = window.upgrade() {
                        if let Err(error) = deck.open_here(&window, &status) {
                            status.set_text(&safe(&error.to_string()));
                        }
                    }
                })
            }),
            ("builtin.close-pane", {
                let deck = deck.clone();
                does(move || deck.close_active())
            }),
            ("builtin.rename-tab", {
                let (window, deck) = (window.downgrade(), deck.clone());
                does(move || {
                    if let Some(window) = window.upgrade() {
                        deck.rename_tab(&window);
                    }
                })
            }),
            ("builtin.move-tab-left", {
                let deck = deck.clone();
                does(move || deck.move_tab(-1))
            }),
            ("builtin.move-tab-right", {
                let deck = deck.clone();
                does(move || deck.move_tab(1))
            }),
            ("builtin.next-tab", {
                let deck = deck.clone();
                does(move || deck.cycle(true))
            }),
            ("builtin.previous-tab", {
                let deck = deck.clone();
                does(move || deck.cycle(false))
            }),
            (
                "builtin.split-terminal",
                split(&window, &deck, &status, false),
            ),
            (
                "builtin.split-terminal-below",
                split(&window, &deck, &status, true),
            ),
            ("builtin.focus-other-pane", {
                let deck = deck.clone();
                does(move || deck.focus_other())
            }),
            ("builtin.widen-pane", {
                let deck = deck.clone();
                does(move || deck.resize_pane(48))
            }),
            ("builtin.narrow-pane", {
                let deck = deck.clone();
                does(move || deck.resize_pane(-48))
            }),
            ("builtin.back-to-terminal", does(dismiss)),
            ("builtin.return", {
                let (window, deck, data) = (window.downgrade(), deck.clone(), data.clone());
                let (panel, inspector, status) = (panel.clone(), inspector.clone(), status.clone());
                let opened = RefCell::new(None::<(String, glib::WeakRef<gtk::Window>)>);
                does(move || {
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    let Some((workspace, origin)) = deck.active_workspace().zip(deck.active())
                    else {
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
                                                deck.focus_live_workspace_pane(
                                                    &terminal, &workspace,
                                                )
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
                })
            }),
            ("builtin.git-graph", {
                let (window, status) = (window.downgrade(), status.clone());
                does(move || {
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    if window.lookup_action(GIT_HISTORY).is_some() {
                        gio::prelude::ActionGroupExt::activate_action(&window, GIT_HISTORY, None);
                    } else {
                        status.set_text("Git Graph requires the bundled Git plugin.");
                    }
                })
            }),
            ("builtin.git-graph-for-another-repository", {
                let host = host.clone();
                does(move || {
                    let Some(window) = host.window.upgrade() else {
                        return;
                    };
                    let Some((provider, command)) = host.history.borrow().clone() else {
                        host.status
                            .set_text("Git Graph requires the bundled Git plugin.");
                        return;
                    };
                    let opener = host.clone();
                    choose_repository(
                        &host.palette,
                        window.upcast_ref(),
                        &host,
                        Rc::new(move |root| {
                            open_plugin_at(&opener, provider.clone(), command.clone(), Some(root))
                        }),
                    );
                })
            }),
            ("builtin.terminal-settings", {
                let (window, deck, data) = (window.downgrade(), deck.clone(), data.clone());
                does(move || {
                    if let Some(window) = window.upgrade() {
                        terminal_settings::open(&window, deck.clone(), data.clone());
                    }
                })
            }),
            ("builtin.find-in-terminal", find(&deck, &find_bar, None)),
            ("builtin.next-match", find(&deck, &find_bar, Some(true))),
            (
                "builtin.previous-match",
                find(&deck, &find_bar, Some(false)),
            ),
            ("builtin.increase-text-size", {
                let deck = deck.clone();
                does(move || deck.zoom(Some(1)))
            }),
            ("builtin.decrease-text-size", {
                let deck = deck.clone();
                does(move || deck.zoom(Some(-1)))
            }),
            ("builtin.reset-text-size", {
                let deck = deck.clone();
                does(move || deck.zoom(None))
            }),
            (
                "builtin.open-worktree-shell",
                open_folder(&window, &deck, &navigation, true),
            ),
            (
                "builtin.open-directory-shell",
                open_folder(&window, &deck, &navigation, false),
            ),
            ("builtin.open-selected-worktree", {
                let (repo, status, navigation) = (repo.clone(), status.clone(), navigation.clone());
                does(move || {
                    let Some(path) = repo.active_id() else {
                        status.set_text("Select a registered worktree first.");
                        return;
                    };
                    let navigation = navigation.clone();
                    glib::spawn_future_local(async move {
                        navigation.open_folder(PathBuf::from(path), true).await;
                    });
                })
            }),
            ("builtin.start-agent", {
                let (repo, panel, status, deck, window) = (
                    repo.clone(),
                    panel.clone(),
                    status.clone(),
                    deck.clone(),
                    window.downgrade(),
                );
                Rc::new(move |action: &gio::SimpleAction| {
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    let active = || deck.active_worktree().ok().map(|(_, path)| path.into());
                    let worktree = if panel.is_visible() {
                        repo.active_id().or_else(active)
                    } else {
                        active().or_else(|| repo.active_id())
                    };
                    let (deck, status, action) = (deck.clone(), status.clone(), action.clone());
                    action.set_enabled(false);
                    glib::spawn_future_local(async move {
                        let worktree = match worktree {
                            Some(path) => Some(path.to_string()),
                            None => choose_path(&window, true)
                                .await
                                .and_then(|path| path.into_os_string().into_string().ok()),
                        };
                        if let Some(worktree) = worktree {
                            if let Err(error) =
                                launch_agent(&window, &deck, worktree, &status).await
                            {
                                status.set_text(&safe(&error.to_string()));
                            }
                        }
                        deck.focus();
                        action.set_enabled(true);
                    });
                })
            }),
            ("builtin.next-attention", {
                let (deck, status) = (deck.clone(), status.clone());
                does(move || {
                    match deck.next_attention() {
                        Some(reason) => status.set_text(&format!("Attention: {reason}")),
                        None => status.set_text("No tabs have requested attention."),
                    }
                    deck.focus();
                })
            }),
            ("builtin.review-changes", {
                let (window, panel, inspector, deck, status) = (
                    window.downgrade(),
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                );
                Rc::new(move |action: &gio::SimpleAction| {
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    let terminal = deck.active();
                    let directory = deck
                        .active_worktree()
                        .ok()
                        .map(|(_, path)| PathBuf::from(path));
                    let (panel, inspector, deck, status, action) = (
                        panel.clone(),
                        inspector.clone(),
                        deck.clone(),
                        status.clone(),
                        action.clone(),
                    );
                    action.set_enabled(false);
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
                                show_workbench(
                                    result,
                                    &panel,
                                    &inspector,
                                    &status,
                                    terminal.as_ref(),
                                );
                            }
                        }
                        deck.focus();
                        action.set_enabled(true);
                    });
                })
            }),
            ("builtin.open-file", {
                let (window, panel, inspector, deck, status) = (
                    window.downgrade(),
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                );
                does(move || {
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
                            let result =
                                gio::spawn_blocking(move || preview_file(&path, None)).await;
                            show_workbench(result, &panel, &inspector, &status, origin.as_ref());
                        }
                        deck.focus();
                    });
                })
            }),
            ("builtin.open-file-reference", {
                let (window, panel, inspector, deck, status) = (
                    window.downgrade(),
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                );
                does(move || {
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
                })
            }),
            ("builtin.inspect-commit", {
                let (window, panel, inspector, deck, status) = (
                    window.downgrade(),
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                );
                Rc::new(move |action: &gio::SimpleAction| {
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
                    let (panel, inspector, deck, status, action) = (
                        panel.clone(),
                        inspector.clone(),
                        deck.clone(),
                        status.clone(),
                        action.clone(),
                    );
                    action.set_enabled(false);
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
                            let request = Request::new(
                                Selection::Commit,
                                selected.hash,
                                Some(selected.worktree),
                            );
                            let result = gio::spawn_blocking(move || inspect(&request)).await;
                            if deck.is_active(&selected.terminal) {
                                match result {
                                    Ok(Ok(view)) => {
                                        panel.set_visible(true);
                                        inspector.present(&view, Some(&selected.terminal));
                                        status.set_text(&safe(&format!(
                                            "Inspecting {}.",
                                            view.title
                                        )));
                                    }
                                    Ok(Err(error)) => status.set_text(&safe(&error.to_string())),
                                    Err(_) => status.set_text("Inspection failed."),
                                }
                            }
                        }
                        if deck.is_active(&selected.terminal) {
                            deck.focus();
                        }
                        action.set_enabled(true);
                    });
                })
            }),
            ("builtin.workshop", {
                let (panel, deck, inspector) = (panel.clone(), deck.clone(), inspector.clone());
                does(move || {
                    if panel.is_visible() {
                        inspector.dismiss(&panel, &deck);
                    } else {
                        panel.set_visible(true);
                        deck.focus();
                    }
                })
            }),
            ("builtin.agent-sessions", {
                let (window, deck, state, status, repo) = (
                    window.downgrade(),
                    deck.clone(),
                    state.clone(),
                    status.clone(),
                    repo.clone(),
                );
                Rc::new(move |action: &gio::SimpleAction| {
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
                                match gio::spawn_blocking(move || work_sessions(&path, &paths))
                                    .await
                                {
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
                })
            }),
        ];
        for (id, tool) in [
            ("builtin.ohjaa-briefing", ToolView::Ohjaa),
            ("builtin.vessa-token-usage", ToolView::Vessa),
            ("builtin.sykli-proof-status", ToolView::Sykli),
        ] {
            let (window, panel, repo, inspector, deck, status) = (
                window.downgrade(),
                panel.clone(),
                repo.clone(),
                inspector.clone(),
                deck.clone(),
                status.clone(),
            );
            builtins.push((
                id,
                does(move || {
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    let (program, _) = tool.command();
                    let Some(executable) = local_tool(program) else {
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
                                gio::spawn_blocking(move || tool.read(&executable, &directory))
                                    .await;
                            show_workbench(result, &panel, &inspector, &status, origin.as_ref());
                        }
                        deck.focus();
                    });
                }),
            ));
        }
        builtins.extend(
            navigation
                .commands()
                .map(|(id, command)| (id, does(move || command()))),
        );
        let commands = Commands::install(
            app,
            &window,
            builtins,
            Box::new({
                let host = host.clone();
                move |provider, command| {
                    let host = host.clone();
                    Rc::new(move |_: &gio::SimpleAction| {
                        open_plugin(&host, provider.clone(), command.clone())
                    })
                }
            }),
        );
        intro_keys(&intro, &intro_hints(&commands));
        wire_plugins(app, &window, &controls, &host, &commands, &intro);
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
                        status.set_text(&attention_hint(&commands));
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

    /// Reload plugins and shortcuts, then run what follows.
    type Refresh = Rc<dyn Fn(Box<dyn FnOnce()>)>;

    /// The registry ID of the bundled Git plugin's history command.
    const GIT_HISTORY: &str = "kajo.git.history";

    fn does(command: impl Fn() + 'static) -> Run {
        Rc::new(move |_| command())
    }

    fn split(
        window: &gtk::ApplicationWindow,
        deck: &Deck,
        status: &gtk::Label,
        stacked: bool,
    ) -> Run {
        let (window, deck, status) = (window.downgrade(), deck.clone(), status.clone());
        does(move || {
            if let Some(window) = window.upgrade() {
                if let Err(error) = deck.split(&window, &status, stacked) {
                    status.set_text(&safe(&error.to_string()));
                }
            }
        })
    }

    /// Open the find bar, or with `direction`, step through its matches
    /// once it is open.
    fn find(deck: &Deck, bar: &Rc<FindBar>, direction: Option<bool>) -> Run {
        let (deck, bar) = (deck.clone(), bar.clone());
        does(move || match direction {
            Some(forward) if bar.is_open() => bar.find(forward),
            _ => {
                if let Some(terminal) = deck.active() {
                    bar.open(terminal);
                }
            }
        })
    }

    /// Choose a local folder, then open a shell there; `worktree` resolves
    /// it to its Git worktree first.
    fn open_folder(
        window: &gtk::ApplicationWindow,
        deck: &Deck,
        navigation: &Navigator,
        worktree: bool,
    ) -> Run {
        let (window, deck, navigation) = (window.downgrade(), deck.clone(), navigation.clone());
        does(move || {
            let Some(window) = window.upgrade() else {
                return;
            };
            let (deck, navigation) = (deck.clone(), navigation.clone());
            glib::spawn_future_local(async move {
                if let Some(path) = choose_path(&window, true).await {
                    navigation.open_folder(path, worktree).await;
                } else {
                    deck.focus();
                }
            });
        })
    }

    /// What to say when a terminal asks for attention, naming the key that
    /// goes there if Next Attention has one.
    pub(super) fn attention_hint(commands: &Commands) -> String {
        match commands.label("builtin.next-attention") {
            Some(key) => format!("A terminal requested attention. Press {key} to go there."),
            None => format!(
                "A terminal requested attention. Run {} from the command palette to go there.",
                actions::builtin("builtin.next-attention").title
            ),
        }
    }

    fn wire_plugins(
        app: &gtk::Application,
        window: &gtk::ApplicationWindow,
        controls: &[gtk::Button; 3],
        host: &PluginHost,
        commands: &Rc<Commands>,
        intro: &gtk::Box,
    ) {
        let (deck, status, palette) = (&host.deck, &host.status, &host.palette);
        // Read plugins and shortcuts off the main thread, then rebuild every
        // action, key and hint from the registry. What cannot be read is
        // named in the status line; the defaults keep working.
        let refresh: Refresh = Rc::new({
            let (plugins_button, graph_button) = (controls[1].downgrade(), controls[2].downgrade());
            let (window, status, host, commands, intro) = (
                window.downgrade(),
                status.clone(),
                host.clone(),
                commands.clone(),
                intro.downgrade(),
            );
            move |after: Box<dyn FnOnce()>| {
                let (window, status, host, commands, intro) = (
                    window.clone(),
                    status.clone(),
                    host.clone(),
                    commands.clone(),
                    intro.clone(),
                );
                let (plugins_button, graph_button) = (plugins_button.clone(), graph_button.clone());
                glib::spawn_future_local(async move {
                    let result = gio::spawn_blocking(Sources::read).await;
                    if window.upgrade().is_none() {
                        return;
                    }
                    let Ok(sources) = result else {
                        status.set_text("Could not load plugins.");
                        after();
                        return;
                    };
                    commands.apply(&sources);
                    host.history.replace(
                        sources
                            .manifests
                            .iter()
                            .flat_map(|provider| {
                                provider
                                    .commands
                                    .iter()
                                    .map(move |command| (provider, command))
                            })
                            .find(|(provider, command)| {
                                kajo::commands::plugin_id(provider, command) == GIT_HISTORY
                            })
                            .filter(|_| commands.has(GIT_HISTORY))
                            .map(|(provider, command)| (provider.clone(), command.clone())),
                    );
                    if let Some(button) = plugins_button.upgrade() {
                        button.set_sensitive(true);
                        button.set_tooltip_text(Some("Browse and run plugin commands"));
                    }
                    if let Some(button) = graph_button.upgrade() {
                        let available = commands.has(GIT_HISTORY);
                        button.set_sensitive(available);
                        button.set_tooltip_text(Some(&if available {
                            actions::builtin("builtin.git-graph").detail.to_owned()
                        } else {
                            "Git Graph requires the bundled Git plugin.".to_owned()
                        }));
                    }
                    if let Some(intro) = intro.upgrade() {
                        intro_keys(&intro, &intro_hints(&commands));
                    }
                    let warnings = commands.warnings();
                    if !warnings.is_empty() {
                        status.set_text(&safe(&warnings.join("\n")));
                    }
                    after();
                });
            }
        });
        refresh(Box::new(|| {}));
        let set_shortcut: Rc<dyn Fn(palette::Entry)> = Rc::new({
            let (commands, refresh, status, deck) = (
                commands.clone(),
                refresh.clone(),
                status.clone(),
                deck.clone(),
            );
            move |row: palette::Entry| {
                let (commands, refresh, status, deck) = (
                    commands.clone(),
                    refresh.clone(),
                    status.clone(),
                    deck.clone(),
                );
                glib::spawn_future_local(async move {
                    if commands.set_shortcut(&row, &status).await {
                        refresh(Box::new(|| {}));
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
                    palette::Entry::choice(
                        &format!("setup.{}", mode.label()),
                        mode.label(),
                        mode.detail(),
                        move || setup(mode),
                    )
                })
                .collect()
        };
        controls[0].connect_clicked({
            let (palette, commands, set_shortcut) =
                (palette.clone(), commands.clone(), set_shortcut.clone());
            move |_| {
                palette.show(
                    palette::Mode::Commands,
                    commands.rows(false),
                    Some(set_shortcut.clone()),
                )
            }
        });
        controls[1].connect_clicked({
            let (palette, commands) = (palette.clone(), commands.clone());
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
                    let mut entries = commands.rows(true);
                    entries.extend(setup_rows());
                    palette.fill(token, entries);
                }));
            }
        });
        controls[2].connect_clicked({
            let commands = commands.clone();
            move |_| commands.run("builtin.git-graph")
        });
        // The palette's own key, which the registry keeps for it.
        let open_palette = gio::SimpleAction::new("commands", None);
        open_palette.connect_activate({
            let button = controls[0].downgrade();
            move |_, _| {
                if let Some(button) = button.upgrade() {
                    button.emit_clicked();
                }
            }
        });
        window.add_action(&open_palette);
        app.set_accels_for_action("win.commands", &[&actions::palette_accelerator()]);
    }

    /// What a plugin command needs from the main window.
    #[derive(Clone)]
    struct PluginHost {
        window: glib::WeakRef<gtk::ApplicationWindow>,
        repo: gtk::ComboBoxText,
        deck: Deck,
        status: gtk::Label,
        plugins: Instrument,
        graph: Instrument,
        palette: Rc<palette::Palette>,
        data: PathBuf,
        /// The bundled Git plugin's history command, once providers load.
        history: Rc<RefCell<Option<(Manifest, PluginCommand)>>>,
    }

    fn open_plugin(host: &PluginHost, provider: Manifest, command: PluginCommand) {
        open_plugin_at(host, provider, command, None);
    }

    /// Run a plugin command. Git Graph uses `explicit` when the person chose
    /// a repository; otherwise it follows the focused shell's live directory
    /// and, outside a checkout, offers the repositories Kajo knows about.
    fn open_plugin_at(
        host: &PluginHost,
        provider: Manifest,
        command: PluginCommand,
        explicit: Option<String>,
    ) {
        let Some(window) = host.window.upgrade() else {
            return;
        };
        let (repo, deck, status) = (&host.repo, host.deck.clone(), host.status.clone());
        let history = provider.id == "kajo.git" && command.id == "history";
        let instrument = if history {
            host.graph.clone()
        } else {
            host.plugins.clone()
        };
        let origin = deck.active();
        let input = if command.context.needs_selection() {
            match origin
                .as_ref()
                .and_then(|terminal| terminal.text_selected(vte::Format::Text))
            {
                Some(text) if !text.trim().is_empty() => serde_json::Value::String(text.into()),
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
        let directory = if history && explicit.is_none() {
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
                if history || command.context.needs_selection() {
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
            let still_active =
                || deck.active() == origin.as_ref().and_then(|origin| origin.upgrade());
            let show = {
                let (window, deck, origin) = (window.clone(), deck.clone(), origin.clone());
                let host = host.clone();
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
                    let switch = history.then(|| repository_switch(&host));
                    let view =
                        plugin_ui::open(&window, provider, command, worktree, input, exit, switch);
                    instrument.track(&view);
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
            } else if history && (directory.is_some() || path.is_none()) {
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
            if history && !still_active() {
                return;
            }
            show(worktree);
        });
    }

    /// The Git Graph view's "Repositories" button: choose again, in place.
    fn repository_switch(host: &PluginHost) -> plugin_ui::Switch {
        let host = host.clone();
        Rc::new(move |window, palette, open| choose_repository(palette, window, &host, open))
    }

    /// Offer the repositories from live shells, saved and recent workspaces
    /// and Workshop in `palette`, most relevant first. "Choose Folder…" is
    /// last, and the only route when Kajo knows of no repository yet. The
    /// palette opens at once and fills when the list is ready.
    fn choose_repository(
        palette: &Rc<palette::Palette>,
        window: &gtk::Window,
        host: &PluginHost,
        open: Rc<dyn Fn(String)>,
    ) {
        let live = host.deck.live_directories();
        repository_chooser(palette, window, &host.data, live, &host.status, open);
    }

    pub(super) fn repository_chooser(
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
            palette::Entry::choice(
                "repository:choose",
                "Choose Folder…",
                "Browse for another Git worktree",
                move || browse(),
            )
        };
        let token = palette.show_loading(
            palette::Mode::Repositories,
            vec![choose_folder.clone()],
            None,
            "Finding the repositories you work in…",
        );
        let (data, status, palette) = (data.to_owned(), status.clone(), palette.clone());
        glib::spawn_future_local(async move {
            let found = match gio::spawn_blocking(move || repositories::gather(&data, &live)).await
            {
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

    fn repository_entry(
        repository: Repository,
        home: Option<&Path>,
        open: Rc<dyn Fn(String)>,
    ) -> palette::Entry {
        let source = match repository.source {
            RepositorySource::Live => "Open in a shell",
            RepositorySource::Saved => "Saved workspace",
            RepositorySource::Recent => "Recent",
            RepositorySource::Registered => "Workshop",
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
        palette::Entry::choice(&id, &safe(&repository.name), &safe(&detail), move || {
            open(root.clone())
        })
    }

    fn local_tool(program: &str) -> Option<PathBuf> {
        glib::find_program_in_path(program).or_else(|| {
            let home = std::env::var_os("HOME").map(PathBuf::from)?;
            [home.join(".local/bin"), home.join(".cargo/bin")]
                .into_iter()
                .map(|path| path.join(program))
                .find(|path| path.is_file())
        })
    }

    async fn show_sessions(
        window: &gtk::ApplicationWindow,
        deck: &Deck,
        report: &WorkSessions,
    ) -> bool {
        fn line(parent: &gtk::Box, text: &str, dim: bool) {
            let label = gtk::Label::new(Some(&safe(text)));
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            label.set_selectable(true);
            if dim {
                label.add_css_class("dim-label");
            }
            parent.append(&label);
        }
        let dialog = gtk::Dialog::builder()
            .transient_for(window)
            .modal(true)
            .title("Agent Sessions")
            .default_width(680)
            .default_height(425)
            .build();
        dialog.add_button("Refresh", gtk::ResponseType::Apply);
        dialog.add_button("Done", gtk::ResponseType::Close);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        list.set_margin_top(12);
        list.set_margin_bottom(12);
        list.set_margin_start(12);
        list.set_margin_end(12);
        line(&list, "Toimija · open and registered worktrees", true);
        if report.partial {
            line(&list, "Some sessions may be missing.", false);
        }
        for notice in &report.notices {
            line(&list, notice, true);
        }
        if report.sessions.is_empty() && !report.partial {
            line(&list, "No Toimija sessions in these worktrees.", true);
        }
        let mut first_jump = None;
        for (index, row) in report.sessions.iter().enumerate() {
            list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let summary = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let live = row.liveness == "active" && row.pid_check == "alive";
            let state = if row.liveness == "stale" {
                "Stale"
            } else if live {
                "Live"
            } else {
                "Unverified"
            };
            let agent = row
                .agent
                .first()
                .map(String::as_str)
                .unwrap_or("Unknown agent");
            line(&summary, &format!("{agent} · {state}"), false);
            if deck.session_tab(row).is_some() {
                let jump = gtk::Button::with_label("Jump to Tab");
                let dialog = dialog.downgrade();
                jump.connect_clicked(move |_| {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.response(gtk::ResponseType::Other(index as u16));
                    }
                });
                if first_jump.is_none() {
                    first_jump = Some(jump.clone());
                }
                summary.append(&jump);
            } else {
                line(
                    &summary,
                    if live { "Outside Kajo" } else { "Not jumpable" },
                    true,
                );
            }
            list.append(&summary);
            line(
                &list,
                row.intent.as_deref().unwrap_or("No intent declared"),
                false,
            );
            line(
                &list,
                &format!(
                    "{} · {}",
                    row.branch.as_deref().unwrap_or("No branch"),
                    row.worktree
                ),
                true,
            );
            if !row.scope.is_empty() {
                line(&list, &format!("Scope: {}", row.scope.join(", ")), true);
            }
        }
        dialog.content_area().append(
            &gtk::ScrolledWindow::builder()
                .vexpand(true)
                .child(&list)
                .build(),
        );
        if let Some(button) = first_jump.as_ref() {
            gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(button));
        }
        let response = dialog.run_future().await;
        dialog.close();
        match response {
            gtk::ResponseType::Apply => true,
            gtk::ResponseType::Other(index) => report
                .sessions
                .get(index as usize)
                .is_some_and(|row| !deck.jump_to_session(row)),
            _ => false,
        }
    }

    fn show_workbench(
        result: std::thread::Result<Result<ViewData>>,
        panel: &gtk::Box,
        inspector: &Inspector,
        status: &gtk::Label,
        origin: Option<&vte::Terminal>,
    ) {
        match result {
            Ok(Ok(view)) => {
                status.set_text(&safe(&view.title));
                inspector.present(&view, origin);
                panel.set_visible(true);
            }
            Ok(Err(error)) => status.set_text(&safe(&error.to_string())),
            Err(_) => status.set_text("The command could not finish."),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{
        actions::{test_application, Commands, Run},
        linux::{
            attention_hint, intro_hints, intro_keys, intro_line, intro_wanted, repository_chooser,
            INTRO_MARKER,
        },
        palette::Palette,
    };
    use gtk::{glib, prelude::*};
    use kajo::commands::{Sources, BUILTINS};
    use std::{
        cell::{Cell, RefCell},
        fs,
        os::unix::fs::DirBuilderExt,
        path::Path,
        process::Command,
        rc::Rc,
        time::{Duration, Instant},
    };

    /// The desktop's command layer over every built-in, each doing nothing.
    fn commands() -> (gtk::ApplicationWindow, std::rc::Rc<Commands>) {
        let app = test_application();
        let window = gtk::ApplicationWindow::new(&app);
        let builtins = BUILTINS
            .iter()
            .map(|builtin| {
                let run: Run = Rc::new(|_| {});
                (builtin.id, run)
            })
            .collect();
        let commands = Commands::install(&app, &window, builtins, Box::new(|_, _| Rc::new(|_| {})));
        (window, commands)
    }

    fn bindings(pairs: &[(&str, &str)]) -> Sources {
        Sources {
            manifests: Vec::new(),
            bindings: pairs
                .iter()
                .map(|(id, chord)| (id.to_string(), chord.to_string()))
                .collect(),
            warnings: Vec::new(),
        }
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
            let line = intro_line(&data, true, &status, {
                let focused = focused.clone();
                move || focused.set(true)
            });
            let (window, commands) = commands();
            let read = |line: &gtk::Box| {
                let mut texts = Vec::new();
                let mut button = None;
                let mut child = line.first_child();
                while let Some(widget) = child {
                    if let Some(found) = widget.downcast_ref::<gtk::Button>() {
                        button = Some(found.clone());
                    } else if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                        texts.push(label.text().to_string());
                    } else {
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
            intro_keys(&line, &intro_hints(&commands));
            assert_eq!(
                read(&line).0,
                "Ctrl+Shift+K commands · Ctrl+Shift+T new tab · Ctrl+Shift+D split · \
                 Ctrl+Shift+F find · settings in the palette"
            );
            // The hints follow the registry: a rebound key moves, a cleared one goes.
            commands.apply(&bindings(&[
                ("builtin.new-shell", "primary+shift+y"),
                ("builtin.find-in-terminal", ""),
            ]));
            intro_keys(&line, &intro_hints(&commands));
            let (texts, button) = read(&line);
            assert_eq!(
                texts,
                "Ctrl+Shift+K commands · Ctrl+Shift+Y new tab · Ctrl+Shift+D split · \
                 settings in the palette"
            );
            window.destroy();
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
    fn the_attention_notice_names_the_key_next_attention_has_now() {
        gtk::test_synced(|| {
            let (window, commands) = commands();
            assert_eq!(
                attention_hint(&commands),
                "A terminal requested attention. Press Ctrl+Shift+N to go there."
            );
            commands.apply(&bindings(&[(
                "builtin.next-attention",
                "primary+alt+shift+n",
            )]));
            assert_eq!(
                attention_hint(&commands),
                "A terminal requested attention. Press Ctrl+Alt+Shift+N to go there."
            );
            commands.apply(&bindings(&[("builtin.next-attention", "")]));
            assert_eq!(
                attention_hint(&commands),
                "A terminal requested attention. Run Next Attention from the command palette \
                 to go there."
            );
            window.destroy();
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
