use crate::{
    palette,
    terminal::{Deck, WorkspaceLayout},
};
use gtk::{gdk, gio, glib, prelude::*};
use kajo::{
    context,
    navigation::{self, Entry},
    resolve_worktree, Error, Result,
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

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

    /// The registry IDs of the commands below.
    pub const COMMANDS: [&'static str; 3] = [
        "builtin.workspaces",
        "builtin.save-workspace",
        "builtin.previous-workspace",
    ];

    pub fn commands(&self) -> [palette::Entry; 3] {
        let [workspaces, save, previous] = Self::COMMANDS;
        [
            palette::Entry::command(workspaces, {
                let navigator = self.clone();
                move || {
                    let navigator = navigator.clone();
                    glib::spawn_future_local(async move { navigator.browse().await });
                }
            }),
            palette::Entry::command(save, {
                let navigator = self.clone();
                move || {
                    let navigator = navigator.clone();
                    glib::spawn_future_local(async move { navigator.save().await });
                }
            }),
            palette::Entry::command(previous, {
                let navigator = self.clone();
                move || match navigator.deck.previous_workspace() {
                    Ok(()) => navigator.status.set_text(""),
                    Err(error) => navigator.error(&error),
                }
            }),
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
            Ok(root) => {
                let saved = self.load().await;
                let warning = saved.as_ref().err().map(ToString::to_string);
                let entry = saved
                    .ok()
                    .and_then(|entries| entries.into_iter().find(|entry| entry.root == root))
                    .unwrap_or_else(|| unsaved(root));
                self.open_entry(&window, entry, worktree, warning.as_deref())
                    .await
            }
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

    async fn open_entry(
        &self,
        window: &gtk::ApplicationWindow,
        entry: Entry,
        worktree: bool,
        storage_error: Option<&str>,
    ) -> Result<()> {
        let root = entry.root.clone();
        let mut skipped = 0;
        if !self.deck.activate_workspace(&root, worktree) {
            let layout = background(move || WorkspaceLayout::prepare(entry)).await?;
            if !self.deck.activate_workspace(&root, worktree) {
                skipped = self.deck.restore_workspace(window, layout, &self.status)?;
            }
        }
        let warning = match storage_error {
            Some(error) => Some(error.to_owned()),
            None => self
                .remember(root)
                .await
                .err()
                .map(|error| error.to_string()),
        };
        let mut notice = String::new();
        if skipped > 0 {
            notice = format!("Skipped {skipped} saved workspace directories that are unavailable.");
        }
        if let Some(error) = warning {
            if !notice.is_empty() {
                notice.push(' ');
            }
            notice.push_str(&format!(
                "Workspace opened, but could not be added to recents: {error}"
            ));
        }
        self.status.set_text(&safe(&notice));
        Ok(())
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

    #[allow(deprecated)]
    async fn choose(&self, window: &gtk::ApplicationWindow) -> Result<()> {
        loop {
            let data = self.data.clone();
            let (stored_entries, attention) = background(move || {
                Ok((
                    navigation::load(&data),
                    context::attention_roots(&data).ok(),
                ))
            })
            .await?;
            let error = stored_entries.as_ref().err().map(ToString::to_string);
            let mut entries = stored_entries.unwrap_or_default();
            let stored = entries.len();
            let live = self.deck.live_workspace_roots();
            let mut known: HashSet<_> = entries.iter().map(|entry| entry.root.clone()).collect();
            for root in &live {
                if known.insert(root.clone()) {
                    entries.push(unsaved(root.clone()));
                }
            }
            let Some((index, forget)) = select(
                window,
                &entries,
                stored,
                &live,
                attention.as_deref(),
                error.as_deref(),
            )
            .await
            else {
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
                return self
                    .open_entry(window, entry, false, error.as_deref())
                    .await;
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

    #[allow(deprecated)]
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

fn unsaved(root: String) -> Entry {
    Entry {
        root,
        name: None,
        tabs: Vec::new(),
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

#[allow(deprecated)]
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

#[allow(deprecated)]
async fn select(
    window: &gtk::ApplicationWindow,
    entries: &[Entry],
    stored: usize,
    live: &[String],
    attention: Option<&[String]>,
    storage_error: Option<&str>,
) -> Option<(usize, bool)> {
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
    if attention.is_none() {
        let unavailable = label("Attention status is unavailable.");
        unavailable.add_css_class("dim-label");
        content.append(&unavailable);
    }
    if let Some(error) = storage_error {
        let warning = label(&format!("Saved workspaces are unavailable: {error}"));
        warning.add_css_class("dim-label");
        content.append(&warning);
    }

    let mut rows = Vec::new();
    let attention: HashSet<_> = attention.into_iter().flatten().collect();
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
        let kind = label(if live.contains(&entry.root) {
            "Open terminal"
        } else if entry.name.is_some() {
            "Saved"
        } else {
            "Recent"
        });
        kind.add_css_class("dim-label");
        heading.append(&kind);
        if attention.contains(&entry.root) {
            let indicator = label("Needs attention");
            indicator.add_css_class("heading");
            heading.append(&indicator);
        }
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
    list.connect_row_selected({
        let dialog = dialog.downgrade();
        move |_, row| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_sensitive(gtk::ResponseType::Accept, row.is_some());
                dialog.set_response_sensitive(
                    FORGET,
                    row.is_some_and(|row| (row.index() as usize) < stored),
                );
            }
        }
    });
    let filter = {
        let (dialog, list, scroll) = (dialog.downgrade(), list.clone(), scroll.clone());
        move |query: &str| {
            let query = query.trim().to_lowercase();
            for (row, name, path) in &rows {
                row.set_visible(name.contains(&query) || path.contains(&query));
            }
            let first = rows
                .iter()
                // Filter state is the row's own property, independent of
                // whether the picker window has been presented yet.
                .find(|(row, _, _)| row.property::<bool>("visible"))
                .map(|row| &row.0);
            list.select_row(first);
            empty.set_visible(first.is_none());
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_sensitive(gtk::ResponseType::Accept, first.is_some());
                dialog.set_response_sensitive(
                    FORGET,
                    first.is_some_and(|row| (row.index() as usize) < stored),
                );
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
                    if row.property::<bool>("visible") {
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
    let selected = list
        .selected_row()
        .filter(|row| row.property::<bool>("visible"));
    dialog.close();
    match (response, selected) {
        (FORGET, Some(row)) if (row.index() as usize) < stored => {
            Some((row.index() as usize, true))
        }
        (gtk::ResponseType::Accept, Some(row)) => Some((row.index() as usize, false)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    #[allow(deprecated)]
    fn picker_marks_attention_and_can_open_with_status_unavailable() {
        gtk::test_synced(|| {
            let window = gtk::ApplicationWindow::builder().build();
            window.present();
            let entries = [Entry {
                root: "/review".into(),
                name: Some("Review".into()),
                tabs: Vec::new(),
            }];
            let roots = ["/review".into()];
            let context = glib::MainContext::default();
            for (attention, expected) in [
                (Some(roots.as_slice()), "Needs attention"),
                (None, "Attention status is unavailable."),
            ] {
                let labels = Rc::new(RefCell::new(Vec::new()));
                glib::idle_add_local_once({
                    let labels = labels.clone();
                    move || {
                        if let Some(dialog) = gtk::Window::list_toplevels()
                            .into_iter()
                            .filter_map(|widget| widget.downcast::<gtk::Dialog>().ok())
                            .find(|dialog| dialog.title().as_deref() == Some("Workspaces"))
                        {
                            collect_labels(dialog.upcast_ref(), &mut labels.borrow_mut());
                            dialog.response(gtk::ResponseType::Accept);
                        }
                    }
                });
                let result = context.block_on(select(&window, &entries, 1, &[], attention, None));
                assert!(
                    labels.borrow().iter().any(|label| label == expected),
                    "Expected {expected:?}, got {:?}",
                    *labels.borrow()
                );
                assert_eq!(result, Some((0, false)));
            }
            window.close();
        });
    }

    fn collect_labels(widget: &gtk::Widget, labels: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            labels.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            collect_labels(&widget, labels);
            child = widget.next_sibling();
        }
    }
}
