use gtk::{gio, glib, prelude::*};
use kajo::plugin::{self, Action, Manifest, PluginCommand, View};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone)]
struct Page {
    command: PluginCommand,
    input: Value,
    content: View,
}

#[derive(Clone, Copy)]
enum Mode {
    Root,
    Child,
    Refresh,
    Updated,
}

struct Pane {
    window: glib::WeakRef<gtk::Window>,
    provider: Manifest,
    worktree: Option<String>,
    back: gtk::Button,
    refresh: gtk::Button,
    close: gtk::Button,
    heading: gtk::Label,
    message: gtk::Label,
    text: gtk::TextView,
    text_scroll: gtk::ScrolledWindow,
    list_scroll: gtk::ScrolledWindow,
    rows: gtk::ListBox,
    buttons: gtk::Box,
    pages: RefCell<Vec<Page>>,
    ticket: RefCell<Option<String>>,
    changing_rows: Cell<bool>,
}

pub fn open(
    parent: &gtk::ApplicationWindow,
    provider: Manifest,
    command: PluginCommand,
    worktree: Option<String>,
    input: Value,
    exit: impl FnOnce() + 'static,
) {
    let window = gtk::Window::builder()
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(670)
        .default_height(540)
        .title("Kajo Workbench")
        .build();
    let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(12);
    root.set_margin_end(12);
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let back = gtk::Button::with_label("Back");
    let heading = gtk::Label::new(Some(&command.label));
    heading.set_hexpand(true);
    heading.set_xalign(0.0);
    let refresh = gtk::Button::with_label("Refresh");
    let close = gtk::Button::with_label("Close Workbench");
    for part in [
        back.upcast_ref::<gtk::Widget>(),
        heading.upcast_ref(),
        refresh.upcast_ref(),
        close.upcast_ref(),
    ] {
        bar.append(part);
    }
    root.append(&bar);
    let message = gtk::Label::new(None);
    message.set_xalign(0.0);
    message.set_wrap(true);
    message.set_selectable(true);
    root.append(&message);
    let text = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .build();
    let text_scroll = gtk::ScrolledWindow::builder()
        .child(&text)
        .min_content_height(92)
        .build();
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
    window.set_child(Some(&root));

    let pane = Rc::new(Pane {
        window: window.downgrade(),
        provider,
        worktree,
        back,
        refresh,
        close,
        heading,
        message,
        text,
        text_scroll,
        list_scroll,
        rows,
        buttons,
        pages: RefCell::new(vec![]),
        ticket: RefCell::new(None),
        changing_rows: Cell::new(false),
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
        let window = window.downgrade();
        move |_, key, _, _| {
            if key != gtk::gdk::Key::Escape {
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
    pane.back.connect_clicked(with_pane(&pane, |pane| {
        pane.stop();
        if pane.pages.borrow().len() > 1 {
            pane.pages.borrow_mut().pop();
        }
        pane.message.set_text("");
        pane.render();
    }));
    pane.refresh.connect_clicked(with_pane(&pane, |pane| {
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
    pane.render();
    if command.confirm {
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
    fn stop(&self) {
        if let Some(ticket) = self.ticket.borrow_mut().take() {
            plugin::cancel(&ticket);
        }
    }

    fn run(self: &Rc<Self>, command: PluginCommand, input: Value, mode: Mode) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.stop();
        let ticket = format!("gtk-plugin-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        self.ticket.replace(Some(ticket.clone()));
        self.message.set_text("Working…");
        self.refresh.set_sensitive(false);
        self.buttons.set_sensitive(false);
        let worktree = self.worktree.clone();
        let provider = self.provider.clone();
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
                            Mode::Root | Mode::Updated => pages.clear(),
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
                    pane.render();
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

    fn render(self: &Rc<Self>) {
        let pages = self.pages.borrow();
        self.back.set_visible(pages.len() > 1);
        self.refresh
            .set_sensitive(pages.last().is_some_and(|page| !page.command.confirm));
        self.changing_rows.set(true);
        while let Some(row) = self.rows.first_child() {
            self.rows.remove(&row);
        }
        let Some(page) = pages.last() else {
            self.changing_rows.set(false);
            self.list_scroll.set_visible(false);
            return;
        };
        self.heading.set_text(&plain(&page.content.title));
        if let Some(window) = self.window.upgrade() {
            window.set_title(Some(&format!(
                "Kajo Workbench — {}",
                plain(&page.content.title)
            )));
        }
        self.text.buffer().set_text(&plain(&page.content.text));
        self.text_scroll.set_vexpand(page.content.rows.is_empty());
        self.list_scroll.set_visible(!page.content.rows.is_empty());
        let graph_columns = page
            .content
            .rows
            .iter()
            .flat_map(|row| row.lanes.iter())
            .map(String::len)
            .max()
            .unwrap_or(0);
        let mut group = "";
        for row in &page.content.rows {
            let item = gtk::Box::new(gtk::Orientation::Vertical, 2);
            if graph_columns == 0 && row.group != group {
                let heading = gtk::Label::builder()
                    .label(plain(&row.group))
                    .xalign(0.0)
                    .build();
                heading.add_css_class("heading");
                item.append(&heading);
                group = &row.group;
            }
            let title = gtk::Label::builder()
                .label(plain(&row.label))
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            title.add_css_class("monospace");
            item.append(&title);
            if !row.detail.is_empty() {
                let detail = gtk::Label::builder()
                    .label(plain(&row.detail))
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                detail.add_css_class("dim-label");
                item.append(&detail);
            }
            if graph_columns == 0 {
                self.rows.append(&item);
            } else {
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                line.append(&graph_lane(row.lanes.clone(), graph_columns));
                item.set_hexpand(true);
                line.append(&item);
                self.rows.append(&line);
            }
        }
        drop(pages);
        self.changing_rows.set(false);
        let first = self.rows.row_at_index(0);
        self.rows.select_row(first.as_ref());
        self.actions(first.as_ref().map(|_| 0));
        if let Some(first) = first {
            first.grab_focus();
        } else {
            self.text.grab_focus();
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
        glib::spawn_future_local(async move {
            if command.confirm && !pane.confirm(&action.label, Some(&row)).await {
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
            .modal(true)
            .text(&text)
            .secondary_text(
                self.worktree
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

fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

fn graph_lane(lines: Vec<String>, columns: usize) -> gtk::DrawingArea {
    const COLOR: [(f64, f64, f64); 6] = [
        (0.35, 0.76, 0.90),
        (0.87, 0.58, 0.29),
        (0.34, 0.73, 0.58),
        (0.67, 0.54, 0.88),
        (0.86, 0.46, 0.65),
        (0.43, 0.57, 0.91),
    ];
    let area = gtk::DrawingArea::builder()
        .content_width((columns * 7 + 10) as i32)
        .content_height((lines.len() * 17).max(36) as i32)
        .build();
    area.set_draw_func(move |_, ctx, _, height| {
        let width = 7.0;
        let height = f64::from(height) / lines.len().max(1) as f64;
        ctx.set_line_width(1.4);
        for (row, line) in lines.iter().enumerate() {
            let top = row as f64 * height;
            let middle = top + height / 2.0;
            for (column, glyph) in line.bytes().enumerate() {
                let x = column as f64 * width + 5.0;
                let (r, g, b) = COLOR[(column / 2) % COLOR.len()];
                ctx.set_source_rgb(r, g, b);
                let ((x1, y1), (x2, y2)) = match glyph {
                    b'*' | b'|' => ((x, top), (x, top + height)),
                    b'/' => ((x - width, top + height), (x + width, top)),
                    b'\\' => ((x - width, top), (x + width, top + height)),
                    b'-' | b'_' | b'.' => ((x - width / 2.0, middle), (x + width / 2.0, middle)),
                    _ => continue,
                };
                ctx.move_to(x1, y1);
                ctx.line_to(x2, y2);
                let _ = ctx.stroke();
                if glyph == b'*' {
                    ctx.arc(x, middle, 3.5, 0.0, std::f64::consts::TAU);
                    let _ = ctx.fill();
                }
            }
        }
    });
    area
}
