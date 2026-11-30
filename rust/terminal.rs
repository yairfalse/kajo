use crate::terminal_settings;
use gtk::{gdk, gio, glib, prelude::*};
use kajo::attention::{issue_attention_token, AttentionSignal, ATTENTION_TOKEN_ENV};
use kajo::context::Source;
use kajo::navigation::{Entry, Tab};
use kajo::preferences::Preferences;
use kajo::workbench::WorkSession;
use kajo::{resolve_worktree, AgentContext, AgentTool, Error, Result, PANE_TOKEN_ENV};
use std::{
    cell::{Cell, RefCell},
    env,
    path::{Path, PathBuf},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};
use vte::prelude::*;

const MAX_PANES: u32 = 12;

fn program_title(title: &str) -> String {
    title.chars().take(256).filter(|ch| {
        !ch.is_control()
            && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }).collect::<String>().trim().chars().take(80).collect()
}

#[derive(Clone)]
pub struct Deck {
    pub widget: gtk::Notebook,
    heading: gtk::Label,
    worktrees: Rc<RefCell<Vec<(vte::Terminal, String)>>>,
    attention: Rc<RefCell<AttentionTabs>>,
    panes: Panes,
    on_focus: PaneFocus,
    on_exit: PaneExit,
    on_appearance: Appearance,
    preferences: Rc<RefCell<Preferences>>,
}

type Panes = Rc<RefCell<Vec<Pane>>>;
type PaneFocus = Rc<RefCell<Option<Box<dyn Fn(&vte::Terminal)>>>>;
type PaneExit = Rc<RefCell<Option<Box<dyn Fn(&str, Option<u8>)>>>>;
type Appearance = Rc<RefCell<Option<Box<dyn Fn(&Preferences)>>>>;
pub type SourceRoute = (String, Source);

struct Pane {
    terminal: glib::WeakRef<vte::Terminal>,
    title: glib::WeakRef<gtk::Label>,
    close: glib::WeakRef<gtk::Button>,
    token: String,
    source_id: String,
    child_pid: Rc<Cell<Option<i32>>>,
    workspace: String,
}

#[derive(Default)]
struct ShellDirectory {
    cwd: Option<String>,
    worktree: Option<String>,
    workspace: Option<String>,
}

impl ShellDirectory {
    fn worktree(path: Option<&str>) -> Self {
        Self {
            cwd: path.map(str::to_owned),
            worktree: path.map(str::to_owned),
            workspace: None,
        }
    }

    fn restored(root: &str, cwd: String) -> Self {
        Self {
            worktree: resolve_worktree(Path::new(&cwd)).ok(),
            cwd: Some(cwd),
            workspace: Some(root.into()),
        }
    }
}

pub struct WorkspaceLayout {
    tabs: Vec<WorkspaceTab>,
    skipped: usize,
}

struct WorkspaceTab {
    title: Option<String>,
    directory: ShellDirectory,
    split: Option<ShellDirectory>,
    stacked: bool,
}

impl WorkspaceLayout {
    // Resolve saved directories off the GTK thread. A surviving split can
    // still open as its own tab if the original first directory is gone.
    pub fn prepare(entry: Entry) -> Result<Self> {
        let mut skipped = 0;
        let mut keep = |cwd: String| {
            if Path::new(&cwd).is_dir() {
                Some(ShellDirectory::restored(&entry.root, cwd))
            } else {
                skipped += 1;
                None
            }
        };
        let mut tabs = Vec::new();
        let saved = if entry.tabs.is_empty() {
            vec![Tab {
                title: None,
                directory: entry.root.clone(),
                split_directory: None,
                stacked: false,
            }]
        } else {
            entry.tabs
        };
        for tab in saved {
            let title = tab.title;
            let stacked = tab.stacked;
            match (keep(tab.directory), tab.split_directory.and_then(&mut keep)) {
                (Some(directory), split) => tabs.push(WorkspaceTab {
                    title,
                    directory,
                    split,
                    stacked,
                }),
                (None, Some(directory)) => tabs.push(WorkspaceTab {
                    title,
                    directory,
                    split: None,
                    stacked: false,
                }),
                (None, None) => {}
            }
        }
        if tabs.is_empty() {
            if !Path::new(&entry.root).is_dir() {
                return Err(Error::new("No workspace directories are available."));
            }
            tabs.push(WorkspaceTab {
                title: None,
                directory: ShellDirectory::restored(&entry.root, entry.root.clone()),
                split: None,
                stacked: false,
            });
        }
        Ok(Self { tabs, skipped })
    }
}

fn active_in(panes: &Panes, page: &gtk::Widget) -> Option<(vte::Terminal, Option<gtk::Label>)> {
    panes.borrow().iter().rev().find_map(|pane| {
        let terminal = pane.terminal.upgrade()?;
        (terminal.parent().as_ref() == Some(page)).then(|| (terminal, pane.title.upgrade()))
    })
}

fn remember(panes: &Panes, terminal: &vte::Terminal) {
    let mut panes = panes.borrow_mut();
    if let Some(index) = panes
        .iter()
        .position(|pane| pane.terminal.upgrade().as_ref() == Some(terminal))
    {
        let pane = panes.remove(index);
        panes.push(pane);
    }
}

fn update_tabs(notebook: &gtk::Notebook, heading: &gtk::Label) {
    let split = (0..notebook.n_pages()).any(|index| {
        notebook
            .nth_page(Some(index))
            .and_downcast::<gtk::Paned>()
            .is_some_and(|page| page.start_child().is_some() && page.end_child().is_some())
    });
    let show = notebook.n_pages() > 1 || split;
    notebook.set_show_tabs(show);
    heading.set_visible(!show);
    if notebook.n_pages() == 0 {
        heading.set_text("");
    }
}

fn tab_name(notebook: &gtk::Notebook, page: &gtk::Widget) -> Option<gtk::Label> {
    notebook.tab_label(page)?.first_child().and_downcast()
}

fn set_heading(notebook: &gtk::Notebook, page: &gtk::Widget, heading: &gtk::Label, title: &str) {
    let custom = tab_name(notebook, page).map(|label| label.text());
    heading.set_text(
        custom
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(title),
    );
}

#[derive(Default)]
struct AttentionTabs {
    sequence: u64,
    tabs: Vec<AttentionTab>,
}

struct AttentionTab {
    widget: glib::WeakRef<vte::Terminal>,
    mark: glib::WeakRef<gtk::Box>,
    token: String,
    launcher: Rc<Cell<Option<(i32, u64)>>>,
    pending: Option<PendingAttention>,
}

struct PendingAttention {
    order: u64,
    reason: String,
    receipt: String,
}

pub struct SelectedCommit {
    pub terminal: vte::Terminal,
    pub worktree: String,
    pub hash: String,
}

impl Deck {
    pub fn new(heading: &gtk::Label, preferences: Preferences) -> Self {
        let widget = gtk::Notebook::new();
        widget.set_vexpand(true);
        widget.set_scrollable(true);
        widget.set_show_border(false);
        widget.set_show_tabs(false);
        widget.add_css_class("kajo-tabs");
        let panes = Panes::default();
        let header = heading.downgrade();
        let known = panes.clone();
        widget.connect_switch_page(move |notebook, page, _| {
            let Some((terminal, label)) = active_in(&known, page) else {
                return;
            };
            if let (Some(header), Some(label)) = (header.upgrade(), label) {
                set_heading(notebook, page, &header, &label.text());
            }
            let notebook = notebook.downgrade();
            let page = page.downgrade();
            let known = known.clone();
            glib::idle_add_local_once(move || {
                if let Some(page) = page
                    .upgrade()
                    .filter(|page| page.is_mapped())
                    .filter(|page| {
                        notebook.upgrade().is_some_and(|notebook| {
                            notebook.nth_page(notebook.current_page()).as_ref() == Some(page)
                        })
                    })
                {
                    let terminal = active_in(&known, &page)
                        .map(|(terminal, _)| terminal)
                        .unwrap_or(terminal);
                    terminal.grab_focus();
                }
            });
        });
        Self {
            widget,
            heading: heading.clone(),
            worktrees: Rc::default(),
            attention: Rc::default(),
            panes,
            on_focus: Rc::default(),
            on_exit: Rc::default(),
            on_appearance: Rc::default(),
            preferences: Rc::new(RefCell::new(preferences)),
        }
    }

    pub fn open_initial(&self, window: &gtk::ApplicationWindow, status: &gtk::Label) -> Result<()> {
        self.start(
            window,
            ShellDirectory::default(),
            status,
            self.shell_args()?,
            None,
            None,
        )
    }

    pub fn open_here(&self, window: &gtk::ApplicationWindow, status: &gtk::Label) -> Result<()> {
        self.start(
            window,
            self.inherited_directory(),
            status,
            self.shell_args()?,
            None,
            None,
        )
    }

    pub fn activate_workspace(&self, root: &str, worktree: bool) -> bool {
        let Some(terminal) = self.recent_pane(|key| key == root) else {
            return false;
        };
        if worktree {
            let mut worktrees = self.worktrees.borrow_mut();
            if !worktrees.iter().any(|(pane, _)| pane == &terminal) {
                worktrees.push((terminal.clone(), root.into()));
            }
        }
        self.activate(&terminal)
    }

    pub fn live_workspace_roots(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        self.panes
            .borrow()
            .iter()
            .rev()
            .filter(|pane| {
                pane.terminal
                    .upgrade()
                    .is_some_and(|terminal| terminal.is_input_enabled())
            })
            .filter(|pane| seen.insert(&pane.workspace))
            .map(|pane| pane.workspace.clone())
            .collect()
    }

    pub fn previous_workspace(&self) -> Result<()> {
        let current = self.active_workspace();
        if self
            .recent_pane(|key| current.as_deref() != Some(key))
            .is_some_and(|terminal| self.activate(&terminal))
        {
            Ok(())
        } else {
            Err(Error::new("No other workspace has a live terminal."))
        }
    }

    fn recent_pane(&self, matches: impl Fn(&str) -> bool) -> Option<vte::Terminal> {
        self.panes.borrow().iter().rev().find_map(|pane| {
            matches(&pane.workspace)
                .then(|| pane.terminal.upgrade())
                .flatten()
                .filter(vte::Terminal::is_input_enabled)
        })
    }

    pub fn workspace_tabs(&self, root: &str) -> Result<Vec<Tab>> {
        let mut tabs = Vec::new();
        for index in 0..self.widget.n_pages() {
            let Some(page) = self
                .widget
                .nth_page(Some(index))
                .and_downcast::<gtk::Paned>()
            else {
                continue;
            };
            let mut directories = Vec::new();
            for terminal in [page.start_child(), page.end_child()]
                .into_iter()
                .flatten()
                .filter_map(|child| child.downcast::<vte::Terminal>().ok())
            {
                if terminal.is_input_enabled()
                    && self.workspace_for(&terminal, false).as_deref() == Some(root)
                {
                    let directory = self
                        .child_directory(&terminal)
                        .and_then(|path| path.into_os_string().into_string().ok())
                        .ok_or_else(|| {
                            Error::new("A live terminal’s local directory is unavailable.")
                        })?;
                    directories.push(directory);
                }
            }
            let mut directories = directories.into_iter();
            if let Some(directory) = directories.next() {
                let split_directory = directories.next();
                tabs.push(Tab {
                    title: tab_name(&self.widget, page.upcast_ref())
                        .map(|label| label.text().to_string())
                        .filter(|title| !title.is_empty()),
                    directory,
                    stacked: split_directory.is_some()
                        && page.orientation() == gtk::Orientation::Vertical,
                    split_directory,
                });
            }
        }
        if tabs.is_empty() {
            return Err(Error::new("Open a live terminal before saving its layout."));
        }
        Ok(tabs)
    }

    pub fn restore_workspace(
        &self,
        window: &gtk::ApplicationWindow,
        layout: WorkspaceLayout,
        status: &gtk::Label,
    ) -> Result<usize> {
        let count: usize = layout
            .tabs
            .iter()
            .map(|tab| 1 + usize::from(tab.split.is_some()))
            .sum();
        if self.panes.borrow().len() + count > MAX_PANES as usize {
            return Err(Error::new(
                "Close some terminals before restoring this workspace layout.",
            ));
        }
        let argv = self.shell_args()?;
        for WorkspaceTab {
            title,
            directory,
            split,
            stacked,
        } in layout.tabs
        {
            let page = gtk::Paned::new(pane_orientation(stacked));
            page.set_resize_start_child(true);
            page.set_resize_end_child(true);
            self.start(
                window,
                directory,
                status,
                argv.clone(),
                None,
                Some(page.clone()),
            )?;
            if let Some(split) = split {
                self.start(
                    window,
                    split,
                    status,
                    argv.clone(),
                    None,
                    Some(page.clone()),
                )?;
            }
            if let Some(title) = title {
                self.set_tab_name(page.upcast_ref(), &title);
            }
        }
        Ok(layout.skipped)
    }

    pub fn split(
        &self,
        window: &gtk::ApplicationWindow,
        status: &gtk::Label,
        stacked: bool,
    ) -> Result<()> {
        let page = self
            .widget
            .nth_page(self.widget.current_page())
            .and_downcast::<gtk::Paned>()
            .ok_or_else(|| Error::new("Open a shell before splitting."))?;
        if page.start_child().is_some() && page.end_child().is_some() {
            return Err(Error::new("This tab already has two panes."));
        }
        page.set_orientation(pane_orientation(stacked));
        self.start(
            window,
            self.inherited_directory(),
            status,
            self.shell_args()?,
            None,
            Some(page),
        )
    }

    pub fn open_agent(
        &self,
        window: &gtk::ApplicationWindow,
        context: &AgentContext,
        tool: AgentTool,
        task: &str,
        status: &gtk::Label,
    ) -> Result<()> {
        self.start(
            window,
            ShellDirectory::worktree(Some(&context.worktree)),
            status,
            tool.launch_args(context, task)?,
            Some(tool.label()),
            None,
        )
    }

    fn shell_args(&self) -> Result<Vec<String>> {
        let settings = self.preferences.borrow();
        let shell = match &settings.shell {
            Some(shell) if settings.validate_shell().is_ok() => shell.clone(),
            _ => login_shell()?,
        };
        Ok(vec![shell, "-i".into()])
    }

    fn inherited_directory(&self) -> ShellDirectory {
        let Some(terminal) = self.active() else {
            return ShellDirectory::default();
        };
        let cwd = self
            .child_directory(&terminal)
            .and_then(|path| path.into_os_string().into_string().ok());
        let worktree = self
            .active_worktree()
            .ok()
            .map(|(_, path)| path)
            .filter(|path| Path::new(path).is_dir())
            .filter(|path| {
                cwd.as_ref()
                    .is_none_or(|cwd| Path::new(cwd).starts_with(path))
            });
        let cwd = cwd.or_else(|| worktree.clone());
        let workspace = self.workspace_for(&terminal, false);
        ShellDirectory {
            cwd,
            worktree,
            workspace,
        }
    }

    fn start(
        &self,
        window: &gtk::ApplicationWindow,
        directory: ShellDirectory,
        status: &gtk::Label,
        argv: Vec<String>,
        title_prefix: Option<&str>,
        split: Option<gtk::Paned>,
    ) -> Result<()> {
        if self.panes.borrow().len() >= MAX_PANES as usize {
            return Err(Error::new("Close a terminal before opening another."));
        }
        let ShellDirectory {
            cwd,
            worktree,
            workspace,
        } = directory;
        let has_directory = cwd.is_some();
        let cwd = cwd
            .or_else(|| env::var("HOME").ok())
            .filter(|cwd| Path::new(cwd).is_absolute() && !cwd.contains('\0'))
            .ok_or_else(|| Error::new("The shell needs an absolute starting directory."))?;
        let title = Path::new(&cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&cwd);
        let title = match title_prefix {
            Some(prefix) => format!("{prefix} · {title}"),
            None if has_directory => title.to_owned(),
            None => "Shell".into(),
        };
        let terminal = vte::Terminal::new();
        terminal_settings::apply(&terminal, &self.preferences.borrow());
        terminal.add_css_class("kajo-screen");
        terminal.set_mouse_autohide(true);
        terminal.set_scroll_on_output(false);
        terminal.set_scroll_on_keystroke(true);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let native_terminal = terminal.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            use gdk::ModifierType as Mods;
            let relevant = Mods::CONTROL_MASK
                | Mods::SHIFT_MASK
                | Mods::ALT_MASK
                | Mods::SUPER_MASK
                | Mods::META_MASK;
            if modifiers & relevant != (Mods::CONTROL_MASK | Mods::SHIFT_MASK) {
                return glib::Propagation::Proceed;
            }
            let Some(terminal) = native_terminal.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::c | gdk::Key::C => terminal.copy_clipboard_format(vte::Format::Text),
                gdk::Key::v | gdk::Key::V => terminal.paste_clipboard(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        terminal.add_controller(keys);

        let label = gtk::Label::new(Some(&title));
        fit_tab_label(&label);
        // A request shows a small square; the tab's description carries the words.
        let mark = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        mark.add_css_class("kajo-attention");
        mark.set_valign(gtk::Align::Center);
        mark.set_tooltip_text(Some("Needs attention"));
        mark.set_visible(false);
        let token = issue_attention_token()?;
        let pane_token = issue_attention_token()?;
        let source_id = issue_attention_token()?;
        let launcher = Rc::new(Cell::new(None));
        let child_pid = Rc::new(Cell::new(None));
        self.attention.borrow_mut().tabs.push(AttentionTab {
            widget: terminal.downgrade(),
            mark: mark.downgrade(),
            token: token.clone(),
            launcher: launcher.clone(),
            pending: None,
        });
        let tab = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        tab.set_tooltip_text(Some(&cwd));
        tab.append(&label);
        tab.append(&mark);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some("Close terminal"));
        close.add_css_class("flat");
        tab.append(&close);
        // New Shell and Split reuse the source workspace, even after cd.
        // Explicit folder or worktree launches begin a new workspace.
        let workspace = workspace.unwrap_or_else(|| cwd.clone());
        if let Some(worktree) = worktree {
            self.worktrees
                .borrow_mut()
                .push((terminal.clone(), worktree));
        }
        let split_page = split.unwrap_or_else(|| {
            let page = gtk::Paned::new(gtk::Orientation::Horizontal);
            page.set_resize_start_child(true);
            page.set_resize_end_child(true);
            page
        });
        if split_page.start_child().is_none() {
            split_page.set_start_child(Some(&terminal));
        } else {
            split_page.set_end_child(Some(&terminal));
            let extent = if split_page.orientation() == gtk::Orientation::Horizontal {
                split_page.width()
            } else {
                split_page.height()
            };
            if extent > 0 {
                split_page.set_position(extent / 2);
            }
        }
        self.panes.borrow_mut().push(Pane {
            terminal: terminal.downgrade(),
            title: label.downgrade(),
            close: close.downgrade(),
            token: pane_token.clone(),
            source_id,
            child_pid: child_pid.clone(),
            workspace: workspace.clone(),
        });
        let index = if let Some(index) = self.widget.page_num(&split_page) {
            if let Some(tabs) = self
                .widget
                .tab_label(&split_page)
                .and_downcast::<gtk::Box>()
            {
                if let Some(name) = tab_name(&self.widget, split_page.upcast_ref()) {
                    bind_tab_title(&name, &label);
                }
                tabs.append(&tab);
            }
            index
        } else {
            let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let name = gtk::Label::new(None);
            fit_tab_label(&name);
            name.set_visible(false);
            bind_tab_title(&name, &label);
            tabs.append(&name);
            tabs.append(&tab);
            let index = self.widget.append_page(&split_page, Some(&tabs));
            self.widget.set_tab_reorderable(&split_page, true);
            index
        };
        terminal.connect_has_focus_notify({
            let (panes, heading, on_focus, label, notebook) = (
                self.panes.clone(),
                self.heading.downgrade(),
                self.on_focus.clone(),
                label.downgrade(),
                self.widget.downgrade(),
            );
            move |terminal| {
                if !terminal.has_focus() {
                    return;
                }
                remember(&panes, terminal);
                if let (Some(heading), Some(label), Some(notebook), Some(page)) = (
                    heading.upgrade(),
                    label.upgrade(),
                    notebook.upgrade(),
                    terminal.parent(),
                ) {
                    set_heading(&notebook, &page, &heading, &label.text());
                }
                if let Some(callback) = on_focus.borrow().as_ref() {
                    callback(terminal);
                }
            }
        });
        update_tabs(&self.widget, &self.heading);
        self.widget.set_current_page(Some(index));
        set_heading(&self.widget, split_page.upcast_ref(), &self.heading, &title);
        if !palette_has_focus(window.upcast_ref()) {
            gtk::prelude::GtkWindowExt::set_focus(window, Some(&terminal));
            terminal.grab_focus();
        }
        let in_progress = Rc::new(std::cell::Cell::new(true));
        label.connect_label_notify({
            let (notebook, terminal, heading, panes) = (
                self.widget.downgrade(),
                terminal.downgrade(),
                self.heading.downgrade(),
                self.panes.clone(),
            );
            move |label| {
                if let (Some(notebook), Some(terminal), Some(heading)) =
                    (notebook.upgrade(), terminal.upgrade(), heading.upgrade())
                {
                    if let Some(page) = notebook.nth_page(notebook.current_page()) {
                        if active_in(&panes, &page).is_some_and(|(active, _)| active == terminal) {
                            set_heading(&notebook, &page, &heading, &label.text());
                        }
                    }
                }
            }
        });
        terminal.connect_window_title_changed({
            let (label, tab, in_progress) =
                (label.downgrade(), tab.downgrade(), in_progress.clone());
            let (base, cwd, agent) = (title.clone(), cwd.clone(), title_prefix.is_some());
            move |terminal| {
                if !in_progress.get() {
                    return;
                }
                let Some((label, tab)) = label.upgrade().zip(tab.upgrade()) else {
                    return;
                };
                let reported = terminal
                    .window_title()
                    .map(|text| program_title(&text))
                    .unwrap_or_default();
                let text = match (reported.is_empty(), agent) {
                    (true, _) => base.clone(),
                    (false, true) => format!("{base} — {reported}"),
                    (false, false) => reported,
                };
                label.set_text(&text);
                tab.set_tooltip_text(Some(&format!("{text}\n{cwd}")));
            }
        });
        terminal.connect_child_exited({
            let in_progress = in_progress.clone();
            let launcher = launcher.clone();
            let child_pid = child_pid.clone();
            let label = label.downgrade();
            let mark = mark.downgrade();
            let on_exit = self.on_exit.clone();
            move |terminal, status| {
                let observed = in_progress.replace(false);
                launcher.set(None);
                child_pid.set(None);
                terminal.set_input_enabled(false);
                if let Some(mark) = mark.upgrade() {
                    show_attention(&mark, false);
                }
                if let Some(label) = label.upgrade() {
                    label.set_text(&format!("{} (ended)", label.text()));
                }
                if observed {
                    if let Some(report) = on_exit.borrow().as_ref() {
                        let code = libc::WIFEXITED(status)
                            .then(|| libc::WEXITSTATUS(status))
                            .and_then(|code| u8::try_from(code).ok());
                        report(&workspace, code);
                    }
                }
            }
        });

        close.connect_clicked({
            let notebook = self.widget.downgrade();
            let worktrees = self.worktrees.clone();
            let attention = self.attention.clone();
            let panes = self.panes.clone();
            let terminal = terminal.downgrade();
            let heading = self.heading.downgrade();
            let window = window.downgrade();
            let in_progress = in_progress.clone();
            move |button| {
                let (Some(notebook), Some(terminal), Some(window)) =
                    (notebook.upgrade(), terminal.upgrade(), window.upgrade())
                else {
                    return;
                };
                let live = in_progress.get();
                let in_progress = in_progress.clone();
                let worktrees = worktrees.clone();
                let attention = attention.clone();
                let panes = panes.clone();
                let heading = heading.clone();
                let button = button.clone();
                button.set_sensitive(false);
                glib::spawn_future_local(async move {
                    let confirmed = if live {
                        let dialog = gtk::MessageDialog::builder()
                            .transient_for(&window)
                            .modal(true)
                            .title("Close Terminal")
                            .text("Close this terminal and its local session?")
                            .build();
                        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
                        dialog.add_button("_Close Terminal", gtk::ResponseType::Accept);
                        dialog.set_default_response(gtk::ResponseType::Cancel);
                        let confirmed = dialog.run_future().await == gtk::ResponseType::Accept;
                        dialog.close();
                        confirmed
                    } else {
                        true
                    };
                    if confirmed {
                        in_progress.set(false);
                        worktrees
                            .borrow_mut()
                            .retain(|(widget, _)| widget != &terminal);
                        attention.borrow_mut().tabs.retain(|tab| {
                            tab.widget
                                .upgrade()
                                .is_some_and(|widget| widget != terminal)
                        });
                        panes
                            .borrow_mut()
                            .retain(|pane| pane.terminal.upgrade().as_ref() != Some(&terminal));
                        if let Some(page) = terminal.parent().and_downcast::<gtk::Paned>() {
                            if let Some(row) = button.parent().and_downcast::<gtk::Box>() {
                                if let Some(tabs) = row.parent().and_downcast::<gtk::Box>() {
                                    tabs.remove(&row);
                                }
                            }
                            if page.start_child().as_ref() == Some(terminal.upcast_ref()) {
                                page.set_start_child(gtk::Widget::NONE);
                                if let Some(peer) = page.end_child() {
                                    page.set_end_child(gtk::Widget::NONE);
                                    page.set_start_child(Some(&peer));
                                }
                            } else {
                                page.set_end_child(gtk::Widget::NONE);
                            }
                            if page.start_child().is_none() {
                                notebook.remove_page(notebook.page_num(&page));
                            }
                            if let Some(heading) = heading.upgrade() {
                                update_tabs(&notebook, &heading);
                                if let Some(page) = notebook.nth_page(notebook.current_page()) {
                                    if let Some((active, title)) = active_in(&panes, &page) {
                                        if let Some(title) = title {
                                            set_heading(&notebook, &page, &heading, &title.text());
                                        }
                                        active.grab_focus();
                                    }
                                }
                            }
                        }
                    } else {
                        button.set_sensitive(true);
                        terminal.grab_focus();
                    }
                });
            }
        });
        let status = status.downgrade();
        let terminal_ref = terminal.downgrade();
        let label = label.downgrade();
        let program = argv[0].clone();
        let token_assignment = format!("{ATTENTION_TOKEN_ENV}={token}");
        let pane_assignment = format!("{PANE_TOKEN_ENV}={pane_token}");
        let launched_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|now| now.as_secs());
        let is_agent = title_prefix.is_some();
        terminal.spawn_async(
            vte::PtyFlags::DEFAULT,
            Some(&cwd),
            &argv.iter().map(String::as_str).collect::<Vec<_>>(),
            &[&token_assignment, &pane_assignment],
            glib::SpawnFlags::SEARCH_PATH,
            || {},
            5_000,
            None::<&gio::Cancellable>,
            move |result| {
                if let Ok(pid) = result.as_ref() {
                    if in_progress.get() {
                        child_pid.set(Some(pid.0));
                        if is_agent {
                            launcher.set(launched_at.map(|time| (pid.0, time)));
                        }
                    }
                }
                if let Err(error) = result {
                    in_progress.set(false);
                    if let Some(terminal) = terminal_ref.upgrade() {
                        terminal.set_input_enabled(false);
                    }
                    if let Some(label) = label.upgrade() {
                        label.set_text(&format!("{title} (failed)"));
                    }
                    if let Some(status) = status.upgrade() {
                        status.set_text(&format!("Could not start {program}: {error}"));
                    }
                }
            },
        );
        Ok(())
    }

    pub fn active(&self) -> Option<vte::Terminal> {
        let page = self.widget.nth_page(self.widget.current_page())?;
        if let Some(terminal) = self
            .widget
            .root()
            .and_downcast::<gtk::Window>()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
            .and_downcast::<vte::Terminal>()
            .filter(|terminal| terminal.parent().as_ref() == Some(&page))
        {
            return Some(terminal);
        }
        active_in(&self.panes, &page).map(|(terminal, _)| terminal)
    }

    pub fn rename_tab(&self, window: &gtk::ApplicationWindow) {
        let Some(page) = self.widget.nth_page(self.widget.current_page()) else {
            return;
        };
        let Some(name) = tab_name(&self.widget, &page) else {
            return;
        };
        let dialog = gtk::Dialog::builder()
            .transient_for(window)
            .modal(true)
            .title("Rename Tab")
            .default_width(330)
            .build();
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Save", gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Accept);
        let field = gtk::Entry::builder()
            .text(name.text())
            .placeholder_text("Automatic title")
            .max_length(80)
            .activates_default(true)
            .build();
        field.update_property(&[gtk::accessible::Property::Label("Tab name")]);
        let content = dialog.content_area();
        content.set_spacing(8);
        content.set_margin_start(16);
        content.set_margin_end(16);
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.append(&field);
        let hint = gtk::Label::new(Some("Leave the name blank to use the shell title."));
        hint.set_xalign(0.0);
        hint.set_wrap(true);
        hint.add_css_class("dim-label");
        content.append(&hint);
        let deck = self.clone();
        gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(&field));
        glib::spawn_future_local(async move {
            let response = dialog.run_future().await;
            if response == gtk::ResponseType::Accept && deck.widget.page_num(&page).is_some() {
                deck.set_tab_name(&page, &field.text());
            }
            dialog.close();
            glib::idle_add_local_once(move || deck.focus());
        });
    }

    fn set_tab_name(&self, page: &gtk::Widget, title: &str) {
        let Some(name) = tab_name(&self.widget, page) else {
            return;
        };
        let title = program_title(title);
        name.set_text(&title);
        name.set_tooltip_text((!title.is_empty()).then_some(title.as_str()));
        name.set_visible(!title.is_empty());
        if self.widget.nth_page(self.widget.current_page()).as_ref() == Some(page) {
            if let Some((_, Some(title))) = active_in(&self.panes, page) {
                set_heading(&self.widget, page, &self.heading, &title.text());
            }
        }
    }

    pub fn on_pane_focus(&self, callback: impl Fn(&vte::Terminal) + 'static) {
        self.on_focus.replace(Some(Box::new(callback)));
    }

    pub fn on_pane_exit(&self, callback: impl Fn(&str, Option<u8>) + 'static) {
        self.on_exit.replace(Some(Box::new(callback)));
    }

    pub fn pane(&self, token: &str) -> Option<vte::Terminal> {
        self.panes
            .borrow()
            .iter()
            .find(|pane| pane.token == token)?
            .terminal
            .upgrade()
    }

    pub fn pane_token(&self) -> Option<String> {
        let active = self.active()?;
        self.panes
            .borrow()
            .iter()
            .find(|pane| pane.terminal.upgrade().as_ref() == Some(&active))
            .map(|pane| pane.token.clone())
    }

    pub fn activate(&self, terminal: &vte::Terminal) -> bool {
        let Some(index) = terminal
            .parent()
            .and_then(|page| self.widget.page_num(&page))
        else {
            return false;
        };
        remember(&self.panes, terminal);
        self.widget.set_current_page(Some(index));
        if let Some(window) = self.widget.root().and_downcast::<gtk::Window>() {
            gtk::prelude::GtkWindowExt::set_focus(&window, Some(terminal));
        }
        terminal.grab_focus();
        true
    }

    pub fn focus_other(&self) {
        if let Some(active) = self.active() {
            if let Some(page) = active.parent().and_downcast::<gtk::Paned>() {
                if let Some(other) = [page.start_child(), page.end_child()]
                    .into_iter()
                    .flatten()
                    .find(|child| child != active.upcast_ref::<gtk::Widget>())
                    .and_downcast::<vte::Terminal>()
                {
                    self.activate(&other);
                }
            }
        }
    }

    pub fn resize_pane(&self, amount: i32) {
        let Some(active) = self.active() else {
            return;
        };
        let Some(page) = active.parent().and_downcast::<gtk::Paned>() else {
            return;
        };
        let (Some(start), Some(_)) = (page.start_child(), page.end_child()) else {
            return;
        };
        let delta = if start == active { amount } else { -amount };
        page.set_position((page.position() + delta).clamp(
            page.property::<i32>("min-position"),
            page.property::<i32>("max-position"),
        ));
    }

    pub fn close_active(&self) {
        let Some(active) = self.active() else {
            return;
        };
        let button = self
            .panes
            .borrow()
            .iter()
            .find(|pane| pane.terminal.upgrade().as_ref() == Some(&active))
            .and_then(|pane| pane.close.upgrade());
        if let Some(button) = button {
            button.emit_clicked();
        }
    }

    pub fn is_active(&self, terminal: &vte::Terminal) -> bool {
        self.active().as_ref() == Some(terminal)
    }

    pub fn focus(&self) {
        if self
            .widget
            .root()
            .and_downcast::<gtk::Window>()
            .is_some_and(|window| palette_has_focus(&window))
        {
            return;
        }
        if let Some(terminal) = self.active() {
            terminal.grab_focus();
        }
    }

    pub fn has_live_sessions(&self) -> bool {
        self.panes.borrow().iter().any(|pane| {
            pane.terminal
                .upgrade()
                .is_some_and(|terminal| terminal.is_input_enabled())
        })
    }

    pub fn stop_observing_exits(&self) {
        self.on_exit.borrow_mut().take();
    }

    pub fn cycle(&self, forward: bool) {
        let count = self.widget.n_pages();
        if let Some(current) = self.widget.current_page().filter(|_| count > 1) {
            let next = if forward {
                (current + 1) % count
            } else {
                (current + count - 1) % count
            };
            self.widget.set_current_page(Some(next));
            // Focus the new tab now rather than in the switch handler's idle
            // callback, so keys typed right after the switch reach it.
            if let Some((terminal, _)) = self
                .widget
                .nth_page(Some(next))
                .and_then(|page| active_in(&self.panes, &page))
            {
                terminal.grab_focus();
            }
        }
    }

    pub fn move_tab(&self, offset: i32) {
        let Some(current) = self.widget.current_page() else {
            return;
        };
        let Some(destination) = current.checked_add_signed(offset) else {
            return;
        };
        if destination >= self.widget.n_pages() {
            return;
        }
        if let Some(page) = self.widget.nth_page(Some(current)) {
            self.widget.reorder_child(&page, Some(destination));
            self.focus();
        }
    }

    pub fn zoom(&self, step: Option<i32>) {
        if let Some(terminal) = self.active() {
            let size = self.preferences.borrow().font_size;
            let scale = step.map_or(1.0, |step| {
                (terminal.font_scale() * size + f64::from(step)).clamp(8.0, 48.0) / size
            });
            terminal.set_font_scale(scale);
        }
    }

    pub fn preferences(&self) -> Preferences {
        self.preferences.borrow().clone()
    }

    pub fn set_preferences(&self, preferences: Preferences) {
        for pane in self.panes.borrow().iter() {
            if let Some(terminal) = pane.terminal.upgrade() {
                terminal_settings::apply(&terminal, &preferences);
            }
        }
        if let Some(callback) = self.on_appearance.borrow().as_ref() {
            callback(&preferences);
        }
        self.preferences.replace(preferences);
    }

    /// Called with the new settings whenever open panes are restyled, so
    /// the window chrome can follow the terminal theme.
    pub fn on_preferences_applied(&self, callback: impl Fn(&Preferences) + 'static) {
        self.on_appearance.replace(Some(Box::new(callback)));
    }

    pub fn note_attention(&self, signal: AttentionSignal, receipt: String) -> Result<SourceRoute> {
        let mut attention = self.attention.borrow_mut();
        attention.sequence = attention.sequence.wrapping_add(1);
        let sequence = attention.sequence;
        let tab = attention
            .tabs
            .iter_mut()
            .find(|tab| signal.matches(&tab.token))
            .ok_or_else(|| Error::new("No open Kajo terminal matches this attention token."))?;
        let terminal = tab
            .widget
            .upgrade()
            .ok_or_else(|| Error::new("That terminal has closed."))?;
        let mark = tab
            .mark
            .upgrade()
            .ok_or_else(|| Error::new("That terminal has closed."))?;
        let mut route = self.source_route(&terminal).ok_or_else(|| {
            Error::new("The attention token no longer belongs to a live terminal.")
        })?;
        route.1.receipt = Some(receipt.clone());
        let seen = tab
            .pending
            .as_ref()
            .map(|pending| pending.order)
            .unwrap_or(sequence);
        tab.pending = Some(PendingAttention {
            order: seen,
            reason: signal.reason,
            receipt,
        });
        show_attention(&mark, true);
        Ok(route)
    }

    pub fn dismiss_attention(&self, workspace: &str, source: &Source) {
        let Some(receipt) = source.receipt.as_deref() else {
            return;
        };
        let terminal = self
            .panes
            .borrow()
            .iter()
            .find(|pane| pane.workspace == workspace && pane.source_id == source.terminal)
            .and_then(|pane| pane.terminal.upgrade());
        let Some(terminal) = terminal else {
            return;
        };
        if let Some(tab) = self.attention.borrow_mut().tabs.iter_mut().find(|tab| {
            tab.widget.upgrade().as_ref() == Some(&terminal)
                && tab
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.receipt == receipt)
        }) {
            tab.pending = None;
            if let Some(mark) = tab.mark.upgrade() {
                show_attention(&mark, false);
            }
        }
    }

    pub fn next_attention(&self) -> Option<String> {
        let (terminal, reason) = {
            let mut attention = self.attention.borrow_mut();
            let tab = attention
                .tabs
                .iter_mut()
                .filter(|tab| {
                    tab.pending.is_some()
                        && tab
                            .widget
                            .upgrade()
                            .is_some_and(|terminal| terminal.is_input_enabled())
                })
                .min_by_key(|tab| tab.pending.as_ref().map(|pending| pending.order))?;
            let reason = tab.pending.take()?.reason;
            if let Some(mark) = tab.mark.upgrade() {
                show_attention(&mark, false);
            }
            (tab.widget.upgrade()?, reason)
        };
        self.activate(&terminal).then_some(reason)
    }

    pub fn worktree_paths(&self) -> Vec<String> {
        self.worktrees
            .borrow()
            .iter()
            .map(|(_, path)| path.clone())
            .collect()
    }

    pub fn session_tab(&self, row: &WorkSession) -> Option<vte::Terminal> {
        if row.pid <= 0 || row.liveness != "active" || row.pid_check != "alive" {
            return None;
        }
        let attention = self.attention.borrow();
        let worktrees = self.worktrees.borrow();
        attention.tabs.iter().find_map(|tab| {
            let (pid, launched_at) = tab.launcher.get()?;
            let terminal = tab.widget.upgrade()?;
            (pid == row.pid
                && launched_at <= row.started_at
                && worktrees
                    .iter()
                    .any(|(widget, path)| widget == &terminal && path == &row.worktree)
                && terminal.parent().is_some())
            .then_some(terminal)
        })
    }

    pub fn jump_to_session(&self, row: &WorkSession) -> bool {
        self.session_tab(row)
            .is_some_and(|terminal| self.activate(&terminal))
    }

    pub fn active_worktree(&self) -> Result<(vte::Terminal, String)> {
        let terminal = self
            .active()
            .ok_or_else(|| Error::new("Open a terminal in a registered worktree."))?;
        let worktree = self
            .worktrees
            .borrow()
            .iter()
            .find(|(pane, _)| pane == &terminal)
            .map(|(_, path)| path.clone())
            .ok_or_else(|| Error::new("Open a terminal in a registered worktree first."))?;
        Ok((terminal, worktree))
    }

    pub fn active_workspace(&self) -> Option<String> {
        self.workspace_for(&self.active()?, false)
    }

    pub fn publication_source(&self, token: &str) -> Option<SourceRoute> {
        let terminal = self.pane(token)?;
        self.source_route(&terminal)
    }

    fn source_route(&self, terminal: &vte::Terminal) -> Option<SourceRoute> {
        // A child can publish using its pane token before VTE delivers the
        // spawn callback. Require an attached, accepting pane here; only
        // live navigation needs the PID reported by that callback.
        if !terminal.is_input_enabled() || terminal.parent().is_none() {
            return None;
        }
        self.panes
            .borrow()
            .iter()
            .find(|pane| pane.terminal.upgrade().as_ref() == Some(terminal))
            .map(|pane| {
                (
                    pane.workspace.clone(),
                    Source {
                        terminal: pane.source_id.clone(),
                        receipt: None,
                    },
                )
            })
    }

    pub fn live_workspace_panes(&self, workspace: &str) -> Vec<(vte::Terminal, String, String)> {
        self.panes
            .borrow()
            .iter()
            .rev()
            .filter_map(|pane| {
                if pane.workspace != workspace || pane.child_pid.get().is_none() {
                    return None;
                }
                let terminal = pane.terminal.upgrade()?;
                let page = terminal.parent().and_downcast::<gtk::Paned>()?;
                let title = tab_name(&self.widget, page.upcast_ref())
                    .map(|label| label.text())
                    .filter(|name| !name.is_empty())
                    .or_else(|| pane.title.upgrade().map(|label| label.text()))
                    .unwrap_or_else(|| "Terminal".into());
                let title = if page.start_child().is_some() && page.end_child().is_some() {
                    let first = page.start_child().as_ref() == Some(terminal.upcast_ref());
                    format!(
                        "{title} ({})",
                        if first { "first pane" } else { "second pane" }
                    )
                } else {
                    title.to_string()
                };
                Some((terminal, pane.source_id.clone(), title))
            })
            .collect()
    }

    pub fn focus_live_workspace_pane(&self, terminal: &vte::Terminal, workspace: &str) -> bool {
        self.workspace_for(terminal, true).as_deref() == Some(workspace) && self.activate(terminal)
    }

    fn workspace_for(&self, terminal: &vte::Terminal, live: bool) -> Option<String> {
        self.panes.borrow().iter().find_map(|pane| {
            (pane.terminal.upgrade().as_ref() == Some(terminal)
                && (!live || pane.child_pid.get().is_some()))
            .then(|| pane.workspace.clone())
        })
    }

    /// Working directories of live shells from /proc (never OSC 7): the
    /// active pane first, then the others, most recently focused first.
    pub fn live_directories(&self) -> Vec<String> {
        let active = self.active();
        let others: Vec<_> = self
            .panes
            .borrow()
            .iter()
            .rev()
            .filter_map(|pane| pane.terminal.upgrade())
            .filter(|terminal| Some(terminal) != active.as_ref())
            .collect();
        active
            .into_iter()
            .chain(others)
            .filter_map(|terminal| self.child_directory(&terminal))
            .filter_map(|path| path.into_os_string().into_string().ok())
            .collect()
    }

    pub fn child_directory(&self, terminal: &vte::Terminal) -> Option<PathBuf> {
        let pid = self.panes.borrow().iter().find_map(|pane| {
            (pane.terminal.upgrade().as_ref() == Some(terminal))
                .then(|| pane.child_pid.get())
                .flatten()
        })?;
        // Use the local PTY child, not an OSC directory supplied by terminal output.
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .filter(|path| path.is_absolute() && path.is_dir())
    }

    pub fn selected_commit(&self) -> Result<SelectedCommit> {
        let (terminal, worktree) = self.active_worktree()?;
        let selection = terminal
            .text_selected(vte::Format::Text)
            .ok_or_else(|| Error::new("Select a Git commit ID in the terminal first."))?;
        let hash = selection.trim();
        if !(7..=64).contains(&hash.len()) || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::new("Select only the hexadecimal Git commit ID."));
        }
        Ok(SelectedCommit {
            terminal,
            worktree,
            hash: hash.into(),
        })
    }
}

/// Show or clear a tab's attention square. Colour is never the only cue:
/// the square is a shape, and the tab carries the words for assistive tools.
fn show_attention(mark: &gtk::Box, pending: bool) {
    mark.set_visible(pending);
    if let Some(tab) = mark.parent() {
        if pending {
            tab.update_property(&[gtk::accessible::Property::Description("Needs attention")]);
        } else {
            tab.reset_property(gtk::AccessibleProperty::Description);
        }
    }
}

/// The command palette keeps the keyboard while it is open: work that
/// finishes in the background (a shell starting, a workspace opening) must
/// not pull typing out of it. The palette is the widget styled `kajo-palette`.
fn palette_has_focus(window: &gtk::Window) -> bool {
    let mut widget = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(current) = widget {
        if current.has_css_class("kajo-palette") {
            return current.is_visible();
        }
        widget = current.parent();
    }
    false
}

fn pane_orientation(stacked: bool) -> gtk::Orientation {
    if stacked {
        gtk::Orientation::Vertical
    } else {
        gtk::Orientation::Horizontal
    }
}

/// GTK gives notebook tabs their minimum width, which for an ellipsized
/// label is a lone "…". Ask for the title's own width, up to a limit.
fn fit_tab_label(label: &gtk::Label) {
    const LIMIT: usize = 28;
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    label.set_max_width_chars(LIMIT as i32);
    let fit = |label: &gtk::Label| {
        let chars = label.text().chars().count().clamp(1, LIMIT);
        label.set_width_chars(chars as i32);
    };
    fit(label);
    label.connect_label_notify(fit);
}

fn bind_tab_title(name: &gtk::Label, automatic: &gtk::Label) {
    name.bind_property("visible", automatic, "visible")
        .invert_boolean()
        .sync_create()
        .build();
}

fn login_shell() -> Result<String> {
    if let Some(shell) = env::var_os("SHELL") {
        let shell = shell
            .into_string()
            .map_err(|_| Error::new("SHELL must be valid UTF-8."))?;
        if !Path::new(&shell).is_absolute() || shell.contains('\0') {
            return Err(Error::new("SHELL must name an absolute executable."));
        }
        return Ok(shell);
    }
    Ok(if Path::new("/usr/bin/zsh").is_file() {
        "/usr/bin/zsh"
    } else {
        "/bin/sh"
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn background_focus_requests_leave_an_open_palette_alone() {
        gtk::test_synced(|| {
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&deck.widget));
            let window = gtk::ApplicationWindow::builder().child(&overlay).build();
            window.present();
            let shell = vec!["/bin/sh".into(), "-c".into(), "sleep 5".into()];
            let status = gtk::Label::new(None);
            deck.start(
                &window,
                ShellDirectory::default(),
                &status,
                shell.clone(),
                None,
                None,
            )
            .unwrap();
            let palette = crate::palette::Palette::install(&overlay, {
                let deck = deck.clone();
                move || deck.focus()
            });
            palette.show(crate::palette::Mode::Commands, Vec::new(), None);
            let in_palette = || palette_has_focus(window.upcast_ref());
            assert!(in_palette());

            // A workspace finishing in the background asks the deck for focus,
            // and a shell started meanwhile would take it too.
            deck.focus();
            deck.start(
                &window,
                ShellDirectory::default(),
                &status,
                shell,
                None,
                None,
            )
            .unwrap();
            assert!(in_palette(), "background work took the keyboard");

            // The first shell's tab is hidden now, so closing the palette
            // falls back to the active shell instead of staying in it.
            palette.dismiss();
            let focus = gtk::prelude::GtkWindowExt::focus(&window);
            assert!(focus
                .as_ref()
                .is_some_and(|widget| widget.is::<vte::Terminal>()));
            assert_eq!(focus, deck.active().map(|terminal| terminal.upcast()));
            window.close();
        });
    }

    #[test]
    fn early_attention_routes_before_the_pty_pid_and_dismisses_only_the_matching_badge() {
        gtk::test_synced(|| {
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            let window = gtk::ApplicationWindow::builder()
                .child(&deck.widget)
                .build();
            window.present();
            deck.start(
                &window,
                ShellDirectory::worktree(Some("/")),
                &gtk::Label::new(None),
                vec!["/bin/sh".into(), "-c".into(), "exit 0".into()],
                None,
                None,
            )
            .unwrap();
            let terminal = deck.panes.borrow()[0].terminal.upgrade().unwrap();
            assert!(deck.live_workspace_panes("/").is_empty());
            let token = deck.attention.borrow().tabs[0].token.clone();
            let submit = |reason: &str| {
                let signal =
                    AttentionSignal::read(AttentionSignal::request(&token, reason).unwrap())
                        .unwrap();
                deck.note_attention(signal, issue_attention_token().unwrap())
                    .unwrap()
            };
            let (workspace, first) = submit("First request");
            let (_, second) = submit("Second request");
            let mark = deck.attention.borrow().tabs[0].mark.upgrade().unwrap();
            deck.dismiss_attention(&workspace, &first);
            assert!(
                mark.property::<bool>("visible"),
                "Older dismissal cleared the current badge"
            );
            deck.dismiss_attention(&workspace, &second);
            assert!(
                !mark.property::<bool>("visible"),
                "Current dismissal did not clear the badge"
            );

            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(3);
            while terminal.is_input_enabled() {
                assert!(Instant::now() < deadline, "The fixture PTY did not exit");
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(deck.source_route(&terminal).is_none());
            window.close();
        });
    }
}
