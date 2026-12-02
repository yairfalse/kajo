//! The Workshop side panel: projects, registered worktrees and the inspector.

use crate::terminal::Deck;
use gtk::{glib, prelude::*};
use kajo::{Error, JsonNode, Result, ViewData, Workspace};
use std::{cell::RefCell, path::PathBuf};

use crate::ui::safe;

#[derive(Default)]
pub(crate) struct State {
    pub(crate) workspace: Workspace,
    pub(crate) path: Option<PathBuf>,
}

impl State {
    pub(crate) fn save(&mut self, next: Workspace) -> Result<()> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| Error::new("Workspace is not available."))?;
        next.save(path)?;
        self.workspace = next;
        Ok(())
    }
}

pub(crate) fn refresh_projects(project: &gtk::ComboBoxText, state: &State, id: Option<&str>) {
    project.remove_all();
    for item in &state.workspace.projects {
        project.append(Some(&item.id), &safe(&item.name));
    }
    if id.is_none_or(|id| !project.set_active_id(Some(id))) {
        project.set_active(Some(0));
    }
}

pub(crate) fn refresh_worktrees(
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

pub(crate) struct Inspector {
    pub(crate) title: gtk::Label,
    pub(crate) stack: gtk::Stack,
    pub(crate) text: gtk::TextView,
    pub(crate) tree: gtk::TreeStore,
    pub(crate) tree_view: gtk::TreeView,
    pub(crate) origin: RefCell<Option<glib::WeakRef<vte::Terminal>>>,
}

impl Inspector {
    pub(crate) fn new(layout: &gtk::Box) -> Self {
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

    pub(crate) fn present(&self, view: &ViewData, origin: Option<&vte::Terminal>) {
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

    pub(crate) fn dismiss(&self, panel: &gtk::Box, deck: &Deck) {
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

    pub(crate) fn fill(&self, parent: Option<&gtk::TreeIter>, node: &JsonNode) {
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

pub(crate) fn show_workbench(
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
