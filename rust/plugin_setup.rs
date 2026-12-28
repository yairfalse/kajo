use gtk::{gio, prelude::*};
use kajo::{
    plugin::{self, Context, Manifest},
    Error, Locations, Result,
};
use std::path::PathBuf;

#[derive(Clone, Copy)]
pub enum Mode {
    Add,
    Import,
    Manage,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::Add, Self::Import, Self::Manage];
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => "Add Command…",
            Self::Import => "Import Manifest…",
            Self::Manage => "Manage Plugins…",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Add => "Plugins · Run a local executable as a palette command",
            Self::Import => "Plugins · Add the commands a manifest file declares",
            Self::Manage => "Plugins · Review or remove registered plugins",
        }
    }
}

pub async fn open(parent: &gtk::ApplicationWindow, mode: Mode) -> Result<Option<String>> {
    match mode {
        Mode::Add => add(parent).await,
        Mode::Import => import(parent).await,
        Mode::Manage => manage(parent).await,
    }
}

async fn background<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    gio::spawn_blocking(f)
        .await
        .map_err(|_| Error::new("Plugin setup did not finish."))?
}

#[allow(deprecated)]
fn dialog(parent: &gtk::ApplicationWindow, title: &str, accept: &str) -> gtk::Dialog {
    let dialog = gtk::Dialog::builder()
        .title(title)
        .transient_for(parent)
        .modal(true)
        .default_width(540)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button(accept, gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Accept);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    dialog
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

fn field(content: &gtk::Box, label: &str) -> gtk::Entry {
    let title = caption(label);
    let entry = gtk::Entry::new();
    title.set_mnemonic_widget(Some(&entry));
    title.set_use_underline(true);
    content.append(&title);
    content.append(&entry);
    entry
}

#[allow(deprecated)]
async fn add(parent: &gtk::ApplicationWindow) -> Result<Option<String>> {
    let dialog = dialog(parent, "Add Command", "Add Command");
    let content = dialog.content_area();
    let name = field(&content, "Command _name");
    let executable = field(&content, "_Executable path");
    executable.set_activates_default(true);
    let browse = gtk::Button::with_label("Browse for Executable…");
    browse.set_halign(gtk::Align::Start);
    browse.connect_clicked({
        let dialog = dialog.downgrade();
        let executable = executable.clone();
        move |_| {
            let Some(dialog) = dialog.upgrade() else {
                return;
            };
            let executable = executable.clone();
            gtk::glib::spawn_future_local(async move {
                let chooser = gtk::FileChooserNative::new(
                    Some("Choose Executable"),
                    Some(&dialog),
                    gtk::FileChooserAction::Open,
                    Some("Choose"),
                    Some("Cancel"),
                );
                if chooser.run_future().await == gtk::ResponseType::Accept {
                    if let Some(path) = chooser
                        .file()
                        .and_then(|file| file.path())
                        .and_then(|path| path.into_os_string().into_string().ok())
                    {
                        executable.set_text(&path);
                    }
                }
                chooser.destroy();
            });
        }
    });
    content.append(&browse);
    content.append(&caption(
        "Arguments (one literal argument per line; no shell)",
    ));
    let arguments = gtk::TextView::builder().monospace(true).build();
    content.append(
        &gtk::ScrolledWindow::builder()
            .min_content_height(70)
            .child(&arguments)
            .build(),
    );
    content.append(&caption("Give this command"));
    let context = gtk::DropDown::from_strings(&[
        "No selected input or worktree",
        "Active worktree",
        "Terminal selection",
        "Worktree and selection",
    ]);
    content.append(&context);
    let confirm = gtk::CheckButton::with_label("Ask before running");
    content.append(&confirm);
    let advanced = gtk::Expander::new(Some("Advanced"));
    let options = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let id = field(&options, "Plugin _ID (optional)");
    advanced.set_child(Some(&options));
    content.append(&advanced);
    content.append(&caption(
        "Adding never runs the command. When run, it has your user permissions.",
    ));
    let error = caption("");
    error.add_css_class("error");
    content.append(&error);
    gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(&name));
    while dialog.run_future().await == gtk::ResponseType::Accept {
        let name = name.text().trim().to_owned();
        let path = PathBuf::from(executable.text().as_str());
        let buffer = arguments.buffer();
        let args = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let args = if args.is_empty() {
            vec![]
        } else {
            args.split('\n').map(str::to_owned).collect()
        };
        let cid = id.text();
        let id = if cid.is_empty() {
            plugin::suggested_id(&name)
        } else {
            cid.to_string()
        };
        let context = [
            Context::None,
            Context::Worktree,
            Context::Selection,
            Context::WorktreeSelection,
        ]
        .get(context.selected() as usize)
        .copied()
        .unwrap_or_default();
        let manifest = plugin::text_manifest(&id, &name, path, args, context, confirm.is_active());
        match register(manifest).await {
            Ok(message) => {
                dialog.close();
                return Ok(Some(message));
            }
            Err(problem) => error.set_text(&problem.to_string()),
        }
    }
    dialog.close();
    Ok(None)
}

async fn register(manifest: Manifest) -> Result<String> {
    background(move || {
        let message = format!("Added {}.", manifest.label);
        plugin::register(&Locations::resolve()?.data, manifest)?;
        Ok(message)
    })
    .await
}

#[allow(deprecated)]
async fn import(parent: &gtk::ApplicationWindow) -> Result<Option<String>> {
    let chooser = gtk::FileChooserNative::new(
        Some("Choose Plugin Manifest"),
        Some(parent),
        gtk::FileChooserAction::Open,
        Some("Review"),
        Some("Cancel"),
    );
    let filter = gtk::FileFilter::new();
    filter.add_pattern("*.json");
    filter.set_name(Some("JSON manifests"));
    chooser.add_filter(&filter);
    let path = (chooser.run_future().await == gtk::ResponseType::Accept)
        .then(|| chooser.file().and_then(|file| file.path()));
    chooser.destroy();
    let Some(path) = path else {
        return Ok(None);
    };
    let path = path.ok_or_else(|| Error::new("Choose a local JSON manifest."))?;
    // Stamp what is reviewed, so registering refuses a changed program.
    let (manifest, stamp) = background(move || {
        let manifest = plugin::read_manifest(&path)?;
        let stamp = manifest.review_stamp();
        Ok((manifest, stamp))
    })
    .await?;
    let dialog = dialog(parent, "Review Plugin Manifest", "Register Plugin");
    let summary = caption(&manifest.registration_summary());
    summary.set_selectable(true);
    dialog.content_area().append(
        &gtk::ScrolledWindow::builder()
            .min_content_height(220)
            .child(&summary)
            .build(),
    );
    let accepted = dialog.run_future().await == gtk::ResponseType::Accept;
    dialog.close();
    if accepted {
        background(move || {
            let message = format!("Added {}.", manifest.label);
            plugin::register_reviewed(&Locations::resolve()?.data, manifest, &stamp)?;
            Ok(message)
        })
        .await
        .map(Some)
    } else {
        Ok(None)
    }
}

#[allow(deprecated)]
async fn manage(parent: &gtk::ApplicationWindow) -> Result<Option<String>> {
    let users = background(|| plugin::registered_plugins(&Locations::resolve()?.data)).await?;
    let dialog = dialog(parent, "Manage Plugins", "Remove…");
    let content = dialog.content_area();
    content.append(&caption(
        "Removing a registration leaves the executable and its saved shortcuts on disk.",
    ));
    let list = gtk::ComboBoxText::new();
    for plugin in &users {
        list.append(
            Some(&plugin.id),
            &format!("{} ({})", plugin.label, plugin.id),
        );
    }
    if users.is_empty() {
        content.append(&caption(
            "No user plugins registered. Kajo manages its bundled Git and Workflow plugins.",
        ));
        dialog.set_response_sensitive(gtk::ResponseType::Accept, false);
    } else {
        list.set_active(Some(0));
        content.append(&list);
    }
    let accept = dialog.run_future().await == gtk::ResponseType::Accept;
    let chosen = list
        .active_id()
        .and_then(|id| users.into_iter().find(|plugin| plugin.id == id));
    dialog.close();
    let Some(manifest) = chosen.filter(|_| accept) else {
        return Ok(None);
    };
    let confirm = gtk::MessageDialog::builder()
        .transient_for(parent)
        .modal(true)
        .text("Remove plugin registration?")
        .secondary_text(&manifest.label)
        .build();
    confirm.add_button("Cancel", gtk::ResponseType::Cancel);
    confirm.add_button("Remove", gtk::ResponseType::Accept);
    let accept = confirm.run_future().await == gtk::ResponseType::Accept;
    confirm.close();
    if !accept {
        return Ok(None);
    }
    background(move || {
        plugin::remove_plugin(&Locations::resolve()?.data, &manifest.id)?;
        Ok(Some(format!("Removed {}.", manifest.label)))
    })
    .await
}
