use gtk::{gdk, gio, glib, pango, prelude::*};
use kajo::{
    context::{
        self, Action, Group, GroupKind, NoteKind, Record, RecordKind, ReviewAction, Snapshot,
        Source, WorktreeChanges,
    },
    ViewData,
};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

pub struct LiveShell {
    pub source_id: String,
    pub title: String,
    pub focus: Rc<dyn Fn() -> bool>,
}

type Dismissed = Rc<dyn Fn(&Source)>;

const CLEAR_EXPLANATION: &str = "This removes this workspace’s saved notes, attention requests, tool publications, observed exits and checkpoint. It does not change worktree files or terminal history.";

struct Pane {
    window: glib::WeakRef<gtk::Window>,
    content: gtk::Box,
    status: gtk::Label,
    refresh: gtk::Button,
    add_note: gtk::Button,
    data: PathBuf,
    workspace: String,
    show_evidence: Box<dyn Fn(ViewData)>,
    live_shells: Box<dyn Fn() -> Vec<LiveShell>>,
    dismissed: Dismissed,
    focus_after_close: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    busy: Cell<bool>,
}

pub fn open(
    parent: &gtk::ApplicationWindow,
    data: PathBuf,
    workspace: String,
    show_evidence: impl Fn(ViewData) + 'static,
    live_shells: impl Fn() -> Vec<LiveShell> + 'static,
    dismissed: impl Fn(&Source) + 'static,
    closed: impl Fn() + 'static,
) -> gtk::Window {
    let window = gtk::Window::builder()
        .title("Return")
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(640)
        .default_height(560)
        .build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(16);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);
    window.set_child(Some(&body));
    let strap = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let path = label(&workspace);
    path.set_wrap(false);
    path.set_ellipsize(pango::EllipsizeMode::Middle);
    path.set_hexpand(true);
    path.set_tooltip_text(Some(&display(&workspace)));
    strap.append(&path);
    let refresh = gtk::Button::with_label("Refresh");
    strap.append(&refresh);
    let add_note = gtk::Button::with_label("Add Note…");
    strap.append(&add_note);
    let close = gtk::Button::with_label("Close");
    strap.append(&close);
    body.append(&strap);

    let status = label("Loading workspace context…");
    status.add_css_class("dim-label");
    body.append(&status);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 14);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&content)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    body.append(&scroll);
    let pane = Rc::new(Pane {
        window: window.downgrade(),
        content,
        status,
        refresh,
        add_note,
        data,
        workspace,
        show_evidence: Box::new(show_evidence),
        live_shells: Box::new(live_shells),
        dismissed: Rc::new(dismissed),
        focus_after_close: RefCell::default(),
        busy: Cell::new(false),
    });
    close.connect_clicked({
        let window = window.downgrade();
        move |_| {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        }
    });
    window.connect_close_request({
        let pane = pane.clone();
        let closed = Rc::new(closed);
        move |_| {
            pane.set_busy(true);
            // Let the window manager return input to the parent before restoring
            // the exact terminal, including its split and tab.
            let closed = closed.clone();
            let focus = pane.focus_after_close.take();
            glib::idle_add_local_once(move || {
                if !focus.is_some_and(|focus| focus()) {
                    closed();
                }
            });
            glib::Propagation::Proceed
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let window = window.downgrade();
        move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(window) = window.upgrade() {
                    window.close();
                }
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
    });
    window.add_controller(keys);
    pane.refresh.connect_clicked({
        let pane = Rc::downgrade(&pane);
        move |_| {
            if let Some(pane) = pane.upgrade() {
                pane.reload(None);
            }
        }
    });
    pane.add_note.connect_clicked({
        let pane = Rc::downgrade(&pane);
        move |_| {
            if let Some(pane) = pane.upgrade() {
                pane.edit_note(None);
            }
        }
    });
    GtkWindowExt::set_focus(&window, Some(&close));
    window.present();
    pane.reload(None);
    window
}

impl Pane {
    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.refresh.set_sensitive(!busy);
        self.add_note.set_sensitive(!busy);
        self.content.set_sensitive(!busy);
    }

    fn reload(self: &Rc<Self>, action: Option<Action>) {
        self.reload_after(action, None);
    }

    fn reload_after(self: &Rc<Self>, action: Option<Action>, source: Option<Source>) {
        if self.busy.get() {
            return;
        }
        self.set_busy(true);
        self.status.set_text("Loading workspace context…");
        let (data, workspace, pane) = (
            self.data.clone(),
            self.workspace.clone(),
            Rc::downgrade(self),
        );
        let dismissed = self.dismissed.clone();
        glib::spawn_future_local(async move {
            let result = if let Some(action) = action {
                let (data, workspace) = (data.clone(), workspace.clone());
                match gio::spawn_blocking(move || context::change(&data, &workspace, action)).await
                {
                    Ok(Ok(())) => {
                        if let Some(source) = source {
                            dismissed(&source);
                        }
                        None
                    }
                    Ok(Err(error)) => Some(Ok(Err(error))),
                    Err(error) => Some(Err(error)),
                }
            } else {
                None
            };
            let result = match result {
                Some(error) => error,
                None => gio::spawn_blocking(move || context::snapshot(&data, &workspace)).await,
            };
            if let Some(pane) = pane.upgrade() {
                pane.set_busy(false);
                match result {
                    Ok(Ok(snapshot)) => pane.render(snapshot),
                    Ok(Err(error)) => pane.status.set_text(&display(&format!("Return: {error}"))),
                    Err(_) => pane.status.set_text("Could not load workspace context."),
                }
            }
        });
    }

    fn render(self: &Rc<Self>, snapshot: Snapshot) {
        while let Some(child) = self.content.first_child() {
            self.content.remove(&child);
        }
        self.status
            .set_text("Tool publications are saved results, not independent verification.");
        let review_action = snapshot.mark_reviewed();
        let revision = snapshot.revision.as_deref();
        let checkpoint = &snapshot.checkpoint;
        let summary = section(&self.content, "Checkpoint");
        let checkpoint_text = match checkpoint {
            Some(checkpoint) => format!("Last seen {}", date(checkpoint.timestamp)),
            None => "No checkpoint yet".into(),
        };
        summary.append(&label(&checkpoint_text));
        let git = match (
            checkpoint
                .as_ref()
                .and_then(|point| point.revision.as_deref()),
            revision,
        ) {
            (Some(previous), Some(current)) if previous != current => {
                format!("Git revision changed: {previous} → {current}")
            }
            (_, Some(current)) => format!("Git revision: {current}"),
            (_, None) => snapshot.revision_status.clone(),
        };
        summary.append(&label(&git));
        if let Some(changes) = snapshot.changes {
            summary.append(&label(&format!(
                "Working tree: {}",
                changes_summary(changes)
            )));
            let comparison = match checkpoint.as_ref().and_then(|point| point.changes) {
                Some(before) if before != changes => {
                    format!("At checkpoint: {}", changes_summary(before))
                }
                Some(_) => "Counts unchanged; file contents may differ.".into(),
                None => "No working-tree counts at the checkpoint.".into(),
            };
            summary.append(&label(&comparison));
        } else if revision.is_some()
            || checkpoint
                .as_ref()
                .is_some_and(|point| point.changes.is_some())
        {
            summary.append(&label("Working-tree counts unavailable."));
        }
        if snapshot.history_trimmed {
            summary.append(&label(
                "Older entries were removed to keep Return within its storage limit. This history is incomplete.",
            ));
        }
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let reviewed = action_button("Mark Seen", self, move |pane| {
            pane.reload(Some(review_action.clone()));
        });
        reviewed.set_tooltip_text(Some(
            "Set a checkpoint at the entries and Git state shown here. Attention requests stay until you dismiss them.",
        ));
        actions.append(&reviewed);
        actions.append(&action_button("Clear Return History…", self, |pane| {
            pane.clear()
        }));
        summary.append(&actions);

        // The core decides the sections, so both desktops group alike.
        let shells = (self.live_shells)();
        if snapshot.groups.is_empty() {
            let empty = section(&self.content, "Nothing to return to yet");
            empty.append(&label(
                "Add a note here, or publish to Kajo from a shell in this workspace.",
            ));
        }
        let mut groups = snapshot.groups.iter().peekable();
        if let Some(group) = groups.next_if(|group| group.kind == GroupKind::Attention) {
            self.render_group(group, &snapshot, &shells);
        }
        self.render_live_shells(&shells);
        for group in groups {
            self.render_group(group, &snapshot, &shells);
        }
    }

    fn render_group(self: &Rc<Self>, group: &Group, snapshot: &Snapshot, shells: &[LiveShell]) {
        let section = section(&self.content, group.title);
        for id in &group.records {
            if let Some(record) = snapshot.records.iter().find(|record| record.id == *id) {
                self.record_row(
                    &section,
                    record,
                    shells,
                    snapshot.review_diagnostics.contains(id),
                );
            }
        }
    }

    fn focus_button(self: &Rc<Self>, title: &str, shell: &LiveShell) -> gtk::Button {
        let focus = shell.focus.clone();
        action_button(title, self, move |pane| {
            if let Some(window) = pane.window.upgrade() {
                pane.focus_after_close.replace(Some(focus.clone()));
                window.close();
            }
        })
    }

    fn render_live_shells(self: &Rc<Self>, shells: &[LiveShell]) {
        let group = section(&self.content, "Live terminals at last refresh");
        if shells.is_empty() {
            group.append(&label(
                "No live terminals in this workspace at last refresh.",
            ));
        }
        for shell in shells {
            let button = self.focus_button(&display(&shell.title), shell);
            button.set_halign(gtk::Align::Start);
            button.set_tooltip_text(Some("Focus this live terminal"));
            group.append(&button);
        }
    }

    fn record_row(
        self: &Rc<Self>,
        group: &gtk::Box,
        record: &Record,
        shells: &[LiveShell],
        diagnostic_available: bool,
    ) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text.set_hexpand(true);
        let title = match record.kind {
            RecordKind::Publication => "Tool publication",
            RecordKind::Attention if record.review.is_some() && record.outstanding => {
                "Review requested · tool report"
            }
            RecordKind::Attention if record.review.is_some() => "Dismissed review · tool report",
            RecordKind::Attention if record.outstanding => "Attention request",
            RecordKind::Attention => "Dismissed attention request",
            RecordKind::TerminalExit => "Observed by Kajo",
            RecordKind::Note => "Note",
            RecordKind::Question => "Question",
            RecordKind::Decision => "Decision",
            RecordKind::Bookmark => "Bookmark",
        };
        let meta = label(&format!("{title} · {}", date(record.timestamp)));
        meta.add_css_class("dim-label");
        text.append(&meta);
        text.append(&label(&record.text));
        let id = record.id;
        if let Some(review) = &record.review {
            let path = label(&review.worktree);
            path.add_css_class("dim-label");
            text.append(&path);
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            text.append(&actions);
            actions.append(&action_button("Open Live Diff", self, move |pane| {
                pane.open_view("Opening the live diff…", move |data, workspace| {
                    context::review_view(data, workspace, id, ReviewAction::Diff)
                });
            }));
            if diagnostic_available {
                actions.append(&action_button("Open Saved Diagnostic", self, move |pane| {
                    pane.open_view("Opening the saved diagnostic…", move |data, workspace| {
                        context::review_view(data, workspace, id, ReviewAction::Diagnostic)
                    });
                }));
            } else if review.diagnostic.is_some() {
                let missing = label("Saved diagnostic no longer available.");
                missing.add_css_class("dim-label");
                text.append(&missing);
            }
        }
        row.append(&text);
        let button = match record.kind {
            RecordKind::Attention if record.outstanding => {
                let source = record.source.clone();
                Some(action_button("Dismiss Request", self, move |pane| {
                    pane.reload_after(Some(Action::DismissAttention { id }), source.clone());
                }))
            }
            RecordKind::Publication if record.has_evidence => {
                Some(action_button("Open Saved Result", self, move |pane| {
                    pane.evidence(id);
                }))
            }
            RecordKind::Publication | RecordKind::Attention | RecordKind::TerminalExit => None,
            kind => {
                let text = record.text.clone();
                Some(action_button("Edit…", self, move |pane| {
                    pane.edit_note(Some((id, kind, text.clone())));
                }))
            }
        };
        if let Some(button) = button {
            button.set_valign(gtk::Align::Center);
            row.append(&button);
        }
        if let Some(source) = &record.source {
            if let Some(shell) = shells
                .iter()
                .find(|shell| shell.source_id == source.terminal)
            {
                let button = self.focus_button("Go to Terminal", shell);
                button.set_valign(gtk::Align::Center);
                row.append(&button);
            } else {
                let unavailable = label("Origin terminal unavailable.");
                unavailable.add_css_class("dim-label");
                text.append(&unavailable);
            }
        }
        group.append(&row);
    }

    fn evidence(self: &Rc<Self>, id: u64) {
        self.open_view(
            "Loading the saved tool publication…",
            move |data, workspace| context::evidence(data, workspace, id),
        );
    }

    fn open_view(
        self: &Rc<Self>,
        message: &str,
        load: impl FnOnce(&Path, &str) -> kajo::Result<ViewData> + Send + 'static,
    ) {
        if self.busy.get() {
            return;
        }
        self.set_busy(true);
        self.status.set_text(message);
        let (data, workspace, pane) = (
            self.data.clone(),
            self.workspace.clone(),
            Rc::downgrade(self),
        );
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || load(&data, &workspace)).await;
            if let Some(pane) = pane.upgrade() {
                pane.set_busy(false);
                match result {
                    Ok(Ok(view)) => {
                        if let Some(window) = pane.window.upgrade() {
                            (pane.show_evidence)(view);
                            window.close();
                        }
                    }
                    Ok(Err(error)) => pane.status.set_text(&display(&error.to_string())),
                    Err(_) => pane.status.set_text("Could not open this Return result."),
                }
            }
        });
    }

    #[allow(deprecated)]
    fn clear(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&window)
            .destroy_with_parent(true)
            .modal(true)
            .text("Clear Return History?")
            .secondary_text(CLEAR_EXPLANATION)
            .build();
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog
            .add_button("Clear Return History", gtk::ResponseType::Accept)
            .add_css_class("destructive-action");
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let pane = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let response = dialog.run_future().await;
            dialog.close();
            if let Some(pane) = pane
                .upgrade()
                .filter(|_| response == gtk::ResponseType::Accept)
            {
                pane.reload(Some(Action::Clear));
            }
        });
    }

    #[allow(deprecated)]
    fn edit_note(self: &Rc<Self>, note: Option<(u64, RecordKind, String)>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let dialog = gtk::Dialog::builder()
            .transient_for(&window)
            .destroy_with_parent(true)
            .modal(true)
            .title(if note.is_some() {
                "Edit Note"
            } else {
                "Add Note"
            })
            .default_width(470)
            .build();
        if note.is_some() {
            let remove = dialog.add_button("Remove Note", gtk::ResponseType::Other(1));
            remove.add_css_class("destructive-action");
        }
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Save", gtk::ResponseType::Accept);
        let body = dialog.content_area();
        body.set_spacing(8);
        body.set_margin_start(12);
        body.set_margin_end(12);
        body.set_margin_top(12);
        body.set_margin_bottom(12);
        let kinds = [
            NoteKind::Note,
            NoteKind::Question,
            NoteKind::Decision,
            NoteKind::Bookmark,
        ];
        let choice = gtk::DropDown::from_strings(&["Note", "Question", "Decision", "Bookmark"]);
        choice.update_property(&[gtk::accessible::Property::Label("Kind")]);
        body.append(&choice);
        let editor = gtk::TextView::new();
        editor.set_wrap_mode(gtk::WrapMode::WordChar);
        editor.update_property(&[gtk::accessible::Property::Label("Note text")]);
        let buffer = editor.buffer();
        if let Some((_, kind, text)) = &note {
            choice.set_selected(match kind {
                RecordKind::Question => 1,
                RecordKind::Decision => 2,
                RecordKind::Bookmark => 3,
                _ => 0,
            });
            buffer.set_text(text);
        }
        let scroll = gtk::ScrolledWindow::builder()
            .min_content_height(130)
            .child(&editor)
            .build();
        body.append(&scroll);
        let limit = label("Up to 1,000 UTF-8 bytes.");
        body.append(&limit);
        let pane = Rc::downgrade(self);
        GtkWindowExt::set_focus(&dialog, Some(&editor));
        glib::spawn_future_local(async move {
            let id = note.map(|(id, _, _)| id);
            loop {
                let action = match dialog.run_future().await {
                    gtk::ResponseType::Accept => {
                        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
                        let trimmed = text.trim();
                        if trimmed.is_empty() || trimmed.len() > 1000 {
                            limit.set_text("Enter a note of 1–1,000 UTF-8 bytes.");
                            continue;
                        }
                        let kind = kinds
                            .get(choice.selected() as usize)
                            .copied()
                            .unwrap_or(NoteKind::Note);
                        Action::SaveNote {
                            id,
                            kind,
                            text: trimmed.into(),
                        }
                    }
                    gtk::ResponseType::Other(1) => {
                        let Some(id) = id else {
                            break;
                        };
                        Action::RemoveNote { id }
                    }
                    _ => break,
                };
                let Some(pane) = pane.upgrade() else {
                    break;
                };
                let (data, workspace) = (pane.data.clone(), pane.workspace.clone());
                dialog.set_sensitive(false);
                let result =
                    gio::spawn_blocking(move || context::change(&data, &workspace, action)).await;
                dialog.set_sensitive(true);
                match result {
                    Ok(Ok(())) => {
                        pane.reload(None);
                        break;
                    }
                    Ok(Err(error)) => limit.set_text(&display(&error.to_string())),
                    Err(_) => limit.set_text("Could not save the note change."),
                }
            }
            dialog.close();
        });
    }
}

fn changes_summary(changes: WorktreeChanges) -> String {
    format!(
        "{} staged, {} unstaged, {} untracked, {} conflicted",
        changes.staged, changes.unstaged, changes.untracked, changes.conflicted
    )
}

fn action_button(
    title: &str,
    pane: &Rc<Pane>,
    action: impl Fn(&Rc<Pane>) + 'static,
) -> gtk::Button {
    let button = gtk::Button::with_label(title);
    let pane = Rc::downgrade(pane);
    button.connect_clicked(move |_| {
        if let Some(pane) = pane.upgrade() {
            action(&pane);
        }
    });
    button
}

fn display(text: &str) -> String {
    text.replace('\0', "�")
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&display(text)));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    label.set_selectable(true);
    label
}

fn section(parent: &gtk::Box, title: &str) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Vertical, 7);
    group.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let heading = label(title);
    heading.set_selectable(false);
    heading.add_css_class("heading");
    group.append(&heading);
    parent.append(&group);
    group
}

fn date(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
        .and_then(|value| value.format("%Y-%m-%d %H:%M").ok())
        .map_or_else(|| "Time unavailable".into(), |value| value.into())
}
