#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Use make run to start the native macOS app.");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod linux {
    use gtk::{gio, glib, prelude::*};
    use kajo::{
        inspect, open_terminal, resolve_worktree, transport::Server, Error, JsonNode, Locations,
        Request, Result, Selection, ViewData, Workspace,
    };
    use std::{
        cell::RefCell,
        path::{Path, PathBuf},
        rc::Rc,
        sync::mpsc,
        thread,
        time::Duration,
    };

    pub fn run() -> glib::ExitCode {
        let app = gtk::Application::new(
            Some("app.kajo.instrument"),
            gio::ApplicationFlags::NON_UNIQUE,
        );
        let failed = Rc::new(std::cell::Cell::new(false));
        let failure = failed.clone();
        app.connect_activate(move |app| {
            if let Some(window) = app.active_window() {
                window.present();
            } else if let Err(error) = workshop(app) {
                eprintln!("kajo-desktop: {error}");
                failure.set(true);
                app.quit();
            }
        });
        let status = app.run_with_args(&["kajo-desktop"]);
        if failed.get() {
            glib::ExitCode::FAILURE
        } else {
            status
        }
    }

    struct State {
        workspace: Workspace,
        path: PathBuf,
    }

    impl State {
        fn save(&mut self, next: Workspace) -> Result<()> {
            next.save(&self.path)?;
            self.workspace = next;
            Ok(())
        }
    }

    enum Event {
        Present(ViewData, Option<mpsc::Sender<()>>),
        Worktree(String, Result<String>),
        Status(String),
    }

    fn safe(text: &str) -> String {
        text.replace('\0', "�")
    }

    fn button(label: &str, row: &gtk::Box) -> gtk::Button {
        let button = gtk::Button::with_label(label);
        row.append(&button);
        button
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
            }
        }

        fn present(&self, view: &ViewData) {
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

    fn workshop(app: &gtk::Application) -> Result<()> {
        let paths = Locations::resolve()?;
        let server = Server::bind(&paths.runtime)?;
        let path = paths.workspace();
        let workspace = Workspace::load(&path)?;
        let state = Rc::new(RefCell::new(State { workspace, path }));
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Kajo — Workshop")
            .default_width(900)
            .default_height(580)
            .build();
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 8);
        layout.set_margin_top(12);
        layout.set_margin_bottom(12);
        layout.set_margin_start(12);
        layout.set_margin_end(12);
        window.set_child(Some(&layout));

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
        let terminal = button("Open Terminal", &worktrees);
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

        let inspector = Inspector::new(&layout);
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_selectable(true);
        layout.append(&status);
        refresh_projects(&project, &state.borrow(), None);
        refresh_worktrees(&repo, &state.borrow(), project.active_id().as_deref(), None);

        let (sender, receiver) = mpsc::sync_channel(8);
        let publisher = sender.clone();
        thread::spawn(move || {
            if let Err(error) = server.serve(|request| {
                let view = inspect(&request)?;
                let (ack, applied) = mpsc::channel();
                publisher
                    .send(Event::Present(view, Some(ack)))
                    .map_err(|_| Error::new("Kajo is closing."))?;
                applied
                    .recv()
                    .map_err(|_| Error::new("Kajo did not install the inspection."))?;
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
            let (repo, status) = (repo.clone(), status.clone());
            move |_| {
                let Some(path) = repo.active_id() else {
                    status.set_text("Select a worktree first.");
                    return;
                };
                match open_terminal(Path::new(path.as_str())) {
                    Ok(()) => status.set_text("Requested a terminal for the selected worktree."),
                    Err(error) => status.set_text(&safe(&error.to_string())),
                }
            }
        });
        inspect_button.connect_clicked({
            let (entry, repo, status, sender) =
                (entry.clone(), repo.clone(), status.clone(), sender.clone());
            move |button| {
                if !button.is_sensitive() {
                    return;
                }
                let selection = match kind.active() {
                    Some(1) => Selection::Path,
                    Some(2) => Selection::Json,
                    _ => Selection::Commit,
                };
                let request = Request::new(
                    selection,
                    entry.text().to_string(),
                    repo.active_id().map(|id| id.to_string()),
                );
                let sender = sender.clone();
                status.set_text("Inspecting…");
                button.set_sensitive(false);
                thread::spawn(move || {
                    let result = match inspect(&request) {
                        Ok(view) => Event::Present(view, None),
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
        for (name, shortcut, button) in [
            ("open-terminal", "<Control><Shift>t", terminal),
            ("paste-inspect", "<Control><Shift>i", paste_button),
        ] {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| button.emit_clicked());
            window.add_action(&action);
            app.set_accels_for_action(&format!("win.{name}"), &[shortcut]);
        }

        let weak_window = window.downgrade();
        glib::timeout_add_local(Duration::from_millis(25), move || {
            if weak_window.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            match receiver.try_recv() {
                Ok(Event::Present(view, ack)) => {
                    inspector.present(&view);
                    status.set_text(&safe(&format!("Inspecting {}.", view.title)));
                    if let Some(ack) = ack {
                        let _ = ack.send(());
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
        });
        window.present();
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    linux::run()
}
