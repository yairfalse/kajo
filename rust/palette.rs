use gtk::{gdk, glib, prelude::*};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone)]
pub struct Entry {
    title: String,
    detail: String,
    action: Rc<dyn Fn()>,
}

impl Entry {
    pub fn new(title: &str, detail: &str, action: impl Fn() + 'static) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            action: Rc::new(action),
        }
    }
}

fn populate(list: &gtk::ListBox, entries: &[Entry], query: &str) -> Vec<Entry> {
    while let Some(row) = list.row_at_index(0) {
        list.remove(&row);
    }
    let query = query.to_lowercase();
    let shown: Vec<_> = entries
        .iter()
        .filter(|entry| {
            let text = format!("{} {}", entry.title, entry.detail).to_lowercase();
            query.split_whitespace().all(|term| text.contains(term))
        })
        .cloned()
        .collect();
    for entry in &shown {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
        content.set_margin_start(8);
        content.set_margin_top(4);
        content.set_margin_bottom(4);
        let title = gtk::Label::new(Some(&entry.title));
        title.set_xalign(0.0);
        content.append(&title);
        let detail = gtk::Label::new(Some(&entry.detail));
        detail.set_xalign(0.0);
        detail.add_css_class("dim-label");
        content.append(&detail);
        list.append(&content);
    }
    list.select_row(list.row_at_index(0).as_ref());
    shown
}

pub fn open(
    window: &gtk::ApplicationWindow,
    entries: Vec<Entry>,
    cancelled: impl FnOnce() + 'static,
) {
    let dialog = gtk::Dialog::builder()
        .transient_for(window)
        .modal(true)
        .title("Kajo Commands")
        .default_width(500)
        .default_height(410)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_start(10);
    content.set_margin_end(10);
    content.set_margin_top(10);
    let search = gtk::Entry::builder()
        .placeholder_text("Search commands")
        .build();
    content.append(&search);
    let list = gtk::ListBox::new();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .build();
    content.append(&scroll);
    let shown = Rc::new(RefCell::new(populate(&list, &entries, "")));
    search.connect_changed({
        let (list, shown) = (list.clone(), shown.clone());
        move |search| *shown.borrow_mut() = populate(&list, &entries, &search.text())
    });
    let selection = Rc::new(RefCell::new(None));
    list.connect_row_activated({
        let (dialog, selection, shown) = (dialog.downgrade(), selection.clone(), shown.clone());
        move |_, row| {
            if let Some(entry) = shown.borrow().get(row.index() as usize) {
                *selection.borrow_mut() = Some(entry.action.clone());
                if let Some(dialog) = dialog.upgrade() {
                    dialog.response(gtk::ResponseType::Accept);
                }
            }
        }
    });
    search.connect_activate({
        let list = list.clone();
        move |_| {
            if let Some(row) = list.selected_row() {
                row.activate();
            }
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed({
        let dialog = dialog.downgrade();
        move |_, key, _, _| {
            let direction = match key {
                gdk::Key::Up => -1,
                gdk::Key::Down => 1,
                gdk::Key::Escape => {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.response(gtk::ResponseType::Cancel);
                    }
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            };
            let index = list.selected_row().map_or(0, |row| row.index());
            if let Some(row) = list.row_at_index(index + direction) {
                list.select_row(Some(&row));
            }
            glib::Propagation::Stop
        }
    });
    search.add_controller(keys);
    gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(&search));
    glib::spawn_future_local(async move {
        let accept = dialog.run_future().await == gtk::ResponseType::Accept;
        dialog.close();
        if let Some(action) = selection.borrow_mut().take().filter(|_| accept) {
            action();
        } else {
            cancelled();
        }
    });
}
