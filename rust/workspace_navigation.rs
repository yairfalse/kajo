use crate::{
    palette,
    terminal::{Deck, WorkspaceLayout},
};
use gtk::{gdk, gio, glib, prelude::*};
use kajo::{
    navigation::{self, Entry},
    resolve_worktree, Error, Result,
};
use std::path::{Path, PathBuf};

const FORGET: gtk::ResponseType = gtk::ResponseType::Other(1);

#[derive(Clone)]
pub struct Navigator {
    window: glib::WeakRef<gtk::ApplicationWindow>,
    deck: Deck,
    status: gtk::Label,
    data: PathBuf,
}

impl Navigator {
    pub fn new(
        window: &gtk::ApplicationWindow,
        deck: &Deck,
        status: &gtk::Label,
        data: &Path,
    ) -> Self {
        Self {
            window: window.downgrade(),
            deck: deck.clone(),
            status: status.clone(),
            data: data.to_owned(),
        }
    }

    pub fn commands(&self) -> [palette::Entry; 3] {
        [
            palette::Entry::new("Workspaces", "Open a saved or recent workspace", {
                let navigator = self.clone();
                move || {
                    let navigator = navigator.clone();
                    glib::spawn_future_local(async move { navigator.browse().await });
                }
            }),
            palette::Entry::new(
                "Save Workspace",
                "Name this workspace and save its shell layout",
                {
                    let navigator = self.clone();
                    move || {
                        let navigator = navigator.clone();
                        glib::spawn_future_local(async move { navigator.save().await });
                    }
                },
            ),
            palette::Entry::new(
                "Previous Workspace",
                "Return to the last other live workspace",
                {
                    let navigator = self.clone();
                    move || match navigator.deck.previous_workspace() {
                        Ok(()) => navigator.status.set_text(""),
                        Err(error) => navigator.error(&error),
                    }
                },
            ),
        ]
    }

    pub async fn open_folder(&self, path: PathBuf, worktree: bool) {
        let result = background(move || {
            let path = if worktree {
                PathBuf::from(resolve_worktree(&path)?)
            } else {
                path
            };
            path.canonicalize()
                .ok()
                .filter(|path| path.is_dir())
                .and_then(|path| path.into_os_string().into_string().ok())
                .ok_or_else(|| Error::new("Choose an accessible local folder with a UTF-8 path."))
        })
        .await;
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let result = match result {
            Ok(root) => match self
                .deck
                .open_workspace_shell(&window, &root, worktree, &self.status)
            {
                Ok(()) => {
                    self.status.set_text("");
                    self.remember(root).await
                }
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.error(&error);
        }
        self.deck.focus();
    }

    async fn load(&self) -> Result<Vec<Entry>> {
        let data = self.data.clone();
        background(move || navigation::load(&data)).await
    }

    async fn remember(&self, root: String) -> Result<()> {
        let data = self.data.clone();
        background(move || navigation::remember(&data, &root)).await
    }

    async fn browse(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let result = self.choose(&window).await;
        if let Err(error) = result {
            self.error(&error);
        }
        self.deck.focus();
    }

    async fn choose(&self, window: &gtk::ApplicationWindow) -> Result<()> {
        loop {
            let mut entries = self.load().await?;
            let Some((index, forget)) = select(window, &entries).await else {
                return Ok(());
            };
            let entry = entries.remove(index);
            if forget {
                let confirmation = gtk::MessageDialog::builder()
                    .transient_for(window)
                    .modal(true)
                    .title("Forget Workspace")
                    .text("Forget this workspace?")
                    .secondary_text("This removes its navigator entry and any saved layout. It leaves open terminals and Return history alone.")
                    .build();
                confirmation.add_button("Cancel", gtk::ResponseType::Cancel);
                confirmation.add_button("_Forget", gtk::ResponseType::Accept);
                confirmation.set_default_response(gtk::ResponseType::Cancel);
                let confirmed = confirmation.run_future().await == gtk::ResponseType::Accept;
                confirmation.close();
                if confirmed {
                    let data = self.data.clone();
                    background(move || navigation::forget(&data, &entry.root)).await?;
                }
            } else {
                let root = entry.root.clone();
                self.status.set_text("");
                if !self.deck.activate_workspace(&root) {
                    let layout = background(move || WorkspaceLayout::prepare(entry)).await?;
                    if !self.deck.activate_workspace(&root) {
                        let skipped = self.deck.restore_workspace(window, layout, &self.status)?;
                        if skipped > 0 {
                            self.status.set_text(&format!(
                                "Skipped {skipped} saved workspace directories that are unavailable."
                            ));
                        }
                    }
                }
                return self.remember(root).await;
            }
        }
    }

    async fn save(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if let Err(error) = self.save_layout(&window).await {
            self.error(&error);
        }
        self.deck.focus();
    }

    async fn save_layout(&self, window: &gtk::ApplicationWindow) -> Result<()> {
        let root = self
            .deck
            .active_workspace()
            .ok_or_else(|| Error::new("Open a live terminal before saving its workspace."))?;
        let tabs = self.deck.workspace_tabs(&root)?;
        let entries = self.load().await?;
        let name = entries
            .iter()
            .find(|entry| entry.root == root)
            .and_then(|entry| entry.name.as_deref())
            .unwrap_or("");
        let dialog = dialog(window, "Save Workspace", 400);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("_Save", gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Accept);
        let content = dialog.content_area();
        let prompt = label("Workspace name");
        content.append(&prompt);
        let field = gtk::Entry::builder()
            .text(name)
            .max_length(256)
            .activates_default(true)
            .build();
        field.update_property(&[gtk::accessible::Property::Label("Workspace name")]);
        content.append(&field);
        let path = label(&root);
        path.add_css_class("monospace");
        path.add_css_class("dim-label");
        content.append(&path);
        content.append(&label(
            "Saves tab names and directories. Restoring opens fresh shells.",
        ));
        let feedback = label("");
        feedback.add_css_class("error");
        feedback.set_visible(false);
        content.append(&feedback);
        gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(&field));
        while dialog.run_future().await == gtk::ResponseType::Accept {
            let (data, root, name, tabs) = (
                self.data.clone(),
                root.clone(),
                field.text().to_string(),
                tabs.clone(),
            );
            dialog.set_sensitive(false);
            let result = background(move || navigation::save(&data, &root, &name, tabs)).await;
            dialog.set_sensitive(true);
            match result {
                Ok(()) => {
                    self.status.set_text("Workspace layout saved.");
                    break;
                }
                Err(error) => {
                    feedback.set_text(&safe(&error.to_string()));
                    feedback.set_visible(true);
                    field.grab_focus();
                }
            }
        }
        dialog.close();
        Ok(())
    }

    fn error(&self, error: &Error) {
        self.status.set_text(&safe(&format!("Workspaces: {error}")));
    }
}

async fn background<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    gio::spawn_blocking(operation)
        .await
        .map_err(|_| Error::new("The workspace operation did not finish."))?
}

fn safe(value: &str) -> String {
    value.replace('\0', "�")
}

fn dialog(window: &gtk::ApplicationWindow, title: &str, width: i32) -> gtk::Dialog {
    let dialog = gtk::Dialog::builder()
        .transient_for(window)
        .modal(true)
        .title(title)
        .default_width(width)
        .build();
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    dialog
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&safe(text)));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

async fn select(window: &gtk::ApplicationWindow, entries: &[Entry]) -> Option<(usize, bool)> {
    let dialog = dialog(window, "Workspaces", 500);
    dialog.set_default_height(370);
    dialog.add_button("_Forget…", FORGET);
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("_Open", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Accept);
    let content = dialog.content_area();
    let search = gtk::Entry::builder()
        .placeholder_text("Search by name or directory")
        .build();
    search.update_property(&[gtk::accessible::Property::Label("Search workspaces")]);
    content.append(&search);
    let list = gtk::ListBox::new();
    list.set_activate_on_single_click(false);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    content.append(&scroll);
    let empty = label(if entries.is_empty() {
        "No workspaces yet. Open a local folder or save this workspace from the command palette."
    } else {
        "No matching workspaces."
    });
    empty.add_css_class("dim-label");
    content.append(&empty);

    let mut rows = Vec::new();
    for entry in entries {
        let title = entry.name.as_deref().unwrap_or_else(|| {
            Path::new(&entry.root)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&entry.root)
        });
        let info = gtk::Box::new(gtk::Orientation::Vertical, 4);
        info.set_margin_start(8);
        info.set_margin_end(8);
        info.set_margin_top(8);
        info.set_margin_bottom(8);
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let name = label(title);
        name.set_hexpand(true);
        heading.append(&name);
        let kind = label(if entry.name.is_some() {
            "Saved"
        } else {
            "Recent"
        });
        kind.add_css_class("dim-label");
        heading.append(&kind);
        info.append(&heading);
        let path = label(&entry.root);
        path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        path.set_single_line_mode(true);
        path.add_css_class("monospace");
        path.set_tooltip_text(Some(&entry.root));
        info.append(&path);
        let row = gtk::ListBoxRow::builder().child(&info).build();
        list.append(&row);
        rows.push((row, title.to_lowercase(), entry.root.to_lowercase()));
    }
    let filter = {
        let (dialog, list, scroll) = (dialog.downgrade(), list.clone(), scroll.clone());
        move |query: &str| {
            let query = query.trim().to_lowercase();
            for (row, name, path) in &rows {
                row.set_visible(name.contains(&query) || path.contains(&query));
            }
            let first = rows
                .iter()
                .find(|(row, _, _)| row.is_visible())
                .map(|row| &row.0);
            list.select_row(first);
            empty.set_visible(first.is_none());
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_sensitive(gtk::ResponseType::Accept, first.is_some());
                dialog.set_response_sensitive(FORGET, first.is_some());
            }
            scroll.vadjustment().set_value(0.0);
        }
    };
    filter("");
    search.connect_changed(move |search| filter(&search.text()));
    search.connect_activate({
        let (dialog, list) = (dialog.downgrade(), list.clone());
        move |_| {
            if let Some(dialog) = dialog.upgrade().filter(|_| list.selected_row().is_some()) {
                dialog.response(gtk::ResponseType::Accept);
            }
        }
    });
    list.connect_row_activated({
        let dialog = dialog.downgrade();
        move |list, row| {
            if let Some(dialog) = dialog.upgrade() {
                list.select_row(Some(row));
                dialog.response(gtk::ResponseType::Accept);
            }
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let (dialog, list, search) = (dialog.downgrade(), list.clone(), search.downgrade());
        move |_, key, _, mods| {
            let Some(dialog) = dialog.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if key == gdk::Key::Escape {
                dialog.response(gtk::ResponseType::Cancel);
                return glib::Propagation::Stop;
            }
            if mods.intersects(gtk::accelerator_get_default_mod_mask())
                || !GtkWindowExt::focus(&dialog)
                    .zip(search.upgrade())
                    .is_some_and(|(focus, search)| focus == search || focus.is_ancestor(&search))
            {
                return glib::Propagation::Proceed;
            }
            let step = match key {
                gdk::Key::Up => -1,
                gdk::Key::Down => 1,
                _ => return glib::Propagation::Proceed,
            };
            if let Some(selected) = list.selected_row() {
                let mut index = selected.index() + step;
                while let Some(row) = list.row_at_index(index) {
                    if row.is_visible() {
                        list.select_row(Some(&row));
                        let rect = row.allocation();
                        scroll
                            .vadjustment()
                            .clamp_page(f64::from(rect.y()), f64::from(rect.y() + rect.height()));
                        break;
                    }
                    index += step;
                }
            }
            glib::Propagation::Stop
        }
    });
    dialog.add_controller(keys);
    GtkWindowExt::set_focus(&dialog, Some(&search));
    let response = dialog.run_future().await;
    let selected = list.selected_row().filter(|row| row.is_visible());
    dialog.close();
    match (response, selected) {
        (gtk::ResponseType::Accept | FORGET, Some(row)) => {
            Some((row.index() as usize, response == FORGET))
        }
        _ => None,
    }
}
