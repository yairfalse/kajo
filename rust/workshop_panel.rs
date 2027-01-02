//! The Workshop side panel: projects, registered worktrees and the inspector.

use gtk::prelude::*;
use kajo::{JsonNode, ViewData};

use crate::ui::{button, safe};
use crate::workspace_state::State;

#[allow(deprecated)]
pub(crate) fn refresh_projects(project: &gtk::ComboBoxText, state: &State, id: Option<&str>) {
    project.remove_all();
    for item in &state.workspace.projects {
        project.append(Some(&item.id), &safe(&item.name));
    }
    if id.is_none_or(|id| !project.set_active_id(Some(id))) {
        project.set_active(Some(0));
    }
}

#[allow(deprecated)]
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

#[allow(deprecated)]
pub(crate) struct Inspector {
    title: gtk::Label,
    stack: gtk::Stack,
    pub(crate) text: gtk::TextView,
    tree: gtk::TreeStore,
    tree_view: gtk::TreeView,
}

impl Inspector {
    #[allow(deprecated)]
    pub(crate) fn new(layout: &gtk::Box) -> Self {
        let title = gtk::Label::new(Some("No inspection yet"));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        title.set_max_width_chars(32);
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

    #[allow(deprecated)]
    pub(crate) fn present(&self, view: &ViewData) {
        let title = safe(&view.title);
        self.title.set_text(&title);
        self.title.set_tooltip_text(Some(&title));
        self.tree.clear();
        self.text.buffer().set_text(&safe(&view.text));
        if let Some(root) = &view.tree {
            self.fill(None, root);
            self.tree_view
                .expand_row(&gtk::TreePath::from_indices(&[0]), false);
            self.stack.set_visible_child_name("tree");
        } else {
            self.stack.set_visible_child_name("text");
            self.show_line(&view.title);
        }
    }

    /// Bring the line that a title names, as in `main.rs:12`, into view. An excerpt marks it.
    fn show_line(&self, title: &str) {
        let buffer = self.text.buffer();
        let (start, end) = buffer.bounds();
        let text = buffer.text(&start, &end, true);
        let line = (title
            .rsplit(':')
            .map_while(|part| part.parse::<usize>().ok()))
        .find_map(|line| {
            text.lines()
                .position(|t| t.starts_with(&format!("> {line:>5}  ")))
        });
        let place = line.and_then(|line| buffer.iter_at_line(line as i32));
        let place = place.unwrap_or(start);
        let mark = (buffer.mark("shown"))
            .unwrap_or_else(|| buffer.create_mark(Some("shown"), &place, true));
        buffer.move_mark(&mark, &place);
        // The panel may be hidden still. Its height, and those of the lines, are known only
        // after it has been laid out, so the first frames do this again.
        let frames = std::cell::Cell::new(0);
        self.text.add_tick_callback(move |text, _| {
            text.scroll_to_mark(&mark, 0.0, true, 0.0, 0.3);
            frames.set(frames.get() + 1);
            if frames.get() < 3 {
                gtk::glib::ControlFlow::Continue
            } else {
                gtk::glib::ControlFlow::Break
            }
        });
    }

    #[allow(deprecated)]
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

/// The Workshop side panel's widgets: projects and their registered
/// worktrees, a manual inspection row, the inspector and the status line
/// the whole window shares.
#[allow(deprecated)]
pub(crate) struct Panel {
    pub(crate) layout: gtk::Box,
    pub(crate) project: gtk::ComboBoxText,
    pub(crate) name: gtk::Entry,
    pub(crate) add: gtk::Button,
    pub(crate) repo: gtk::ComboBoxText,
    pub(crate) register: gtk::Button,
    pub(crate) open_selected: gtk::Button,
    pub(crate) kind: gtk::ComboBoxText,
    pub(crate) entry: gtk::Entry,
    pub(crate) inspect: gtk::Button,
    pub(crate) paste: gtk::Button,
    pub(crate) back: gtk::Button,
    pub(crate) inspector: Inspector,
    pub(crate) status: gtk::Label,
}

impl Panel {
    pub(crate) fn beside(&self, surface: &gtk::Overlay) -> gtk::Paned {
        let split = gtk::Paned::new(gtk::Orientation::Horizontal);
        split.set_start_child(Some(surface));
        split.set_end_child(Some(&self.layout));
        split.set_resize_start_child(true);
        split.set_resize_end_child(false);
        split.set_shrink_end_child(false);
        split.set_vexpand(true);
        split
    }

    #[allow(deprecated)]
    pub(crate) fn build() -> Self {
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 8);
        layout.add_css_class("kajo-instrument");

        // A long project name or absolute path must not force the shell
        // out of the split. Keep the complete values in the combo model.
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let row = || {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            controls.append(&line);
            line
        };
        let selector = |label: &str| {
            let line = row();
            let combo = gtk::ComboBoxText::new();
            let label = gtk::Label::new(Some(label));
            label.set_mnemonic_widget(Some(&combo));
            line.append(&label);
            combo.set_hexpand(true);
            // Constrain the closed selector, not the list of alternatives.
            // Two paths may differ only in their middle components.
            combo.set_popup_fixed_width(false);
            for cell in combo.cells() {
                if let Ok(text) = cell.downcast::<gtk::CellRendererText>() {
                    text.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                }
            }
            combo.connect_changed(|combo| combo.set_tooltip_text(combo.active_text().as_deref()));
            line.append(&combo);
            combo
        };
        let project = selector("Project");
        let projects = row();
        let name = gtk::Entry::builder()
            .placeholder_text("New project name")
            .hexpand(true)
            .build();
        projects.append(&name);
        let add = button("Add Project", &projects);

        let repo = selector("Worktree");
        let worktrees = row();
        let register = button("Register…", &worktrees);
        let open_selected = button("Open Selected Worktree", &worktrees);

        let inputs = row();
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
        let actions = row();
        let inspect = button("Inspect", &actions);
        let paste = button("Paste & Inspect", &actions);
        // Keep Back and the result outside the scrollable controls at
        // large text sizes. A person can still widen the panel by hand.
        let scroll = gtk::ScrolledWindow::builder()
            .child(&controls)
            .min_content_width(320)
            .max_content_width(400)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .build();
        layout.append(&scroll);

        let back = button("Back to Terminal", &layout);
        let inspector = Inspector::new(&layout);
        // Shown in the line under the shell, which `hints::bottom_line` sets up.
        let status = gtk::Label::new(None);
        status.add_css_class("kajo-status");
        Self {
            layout,
            project,
            name,
            add,
            repo,
            register,
            open_selected,
            kind,
            entry,
            inspect,
            paste,
            back,
            inspector,
            status,
        }
    }
}

#[test]
#[allow(deprecated)]
fn long_names_leave_room_for_the_terminal_beside_the_inspector() {
    gtk::test_synced(|| {
        let panel = Panel::build();
        let path = format!("/work/{}/repo", "long-component/".repeat(20));
        panel.repo.append(Some(&path), &path);
        panel.repo.set_active(Some(0));
        panel.project.append_text(&"project ".repeat(50));
        panel.project.set_active(Some(0));
        panel.inspector.title.set_text(&path);
        let terminal = gtk::Overlay::new();
        let split = panel.beside(&terminal);
        split.add_css_class("kajo-window");
        let display = split.display();
        let style = gtk::CssProvider::new();
        let palette = kajo::theme::Palette::resolve(&Default::default());
        style.load_from_data(&crate::chrome::css(&palette.chrome));
        gtk::style_context_add_provider_for_display(
            &display,
            &style,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        split.allocate(900, 580, -1, None);
        gtk::style_context_remove_provider_for_display(&display, &style);
        assert!(
            terminal.width() >= 450 && panel.layout.width() >= 320,
            "terminal {} / inspector {} in a 900px window",
            terminal.width(),
            panel.layout.width()
        );
        assert_eq!(panel.repo.active_id().as_deref(), Some(path.as_str()));
    });
}

#[test]
fn a_file_at_a_line_shows_that_line_and_the_next_result_starts_at_its_top() {
    gtk::test_synced(|| {
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let inspector = Inspector::new(&layout);
        let window = gtk::Window::builder().child(&layout).build();
        window.set_default_size(320, 160);
        window.present();
        let lines = (13..38).map(|n| {
            let mark = if n == 25 { '>' } else { ' ' };
            format!("{mark} {n:>5}  text")
        });
        let text = lines.collect::<Vec<_>>().join("\n");
        for (title, line) in [("/a.rs:25", 12), ("/a.rs", 0), ("/a.rs:25:3", 12)] {
            inspector.present(&ViewData {
                title: title.into(),
                text: text.clone(),
                tree: None,
            });
            let seen = || {
                let view = &inspector.text;
                let place = view.buffer().iter_at_line(line).unwrap();
                let (at, shown) = (view.iter_location(&place), view.visible_rect());
                at.height() > 0
                    && at.y() >= shown.y()
                    && at.y() + at.height() <= shown.y() + shown.height()
            };
            let start = std::time::Instant::now();
            while !seen() {
                assert!(start.elapsed().as_secs() < 5, "{title}");
                gtk::glib::MainContext::default().iteration(false);
            }
        }
        window.destroy();
    });
}
