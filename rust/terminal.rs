//! The terminal deck as GTK draws it. `kajo::deck` decides what is open,
//! which pane has focus, what each tab is called and who asked for
//! attention; this file owns the widgets and the PTYs, tells the model what
//! happened and draws what it says.

#[cfg(feature = "ghostty-pane")]
use crate::places::{self, Place};
use crate::{screen, terminal_settings};
use gtk::{gdk, gio, glib, prelude::*};
use kajo::attention::{AttentionSignal, ATTENTION_TOKEN_ENV};
use kajo::context::Source;
use kajo::deck::{self as model, Layout, Open, PaneId, Split};
use kajo::navigation::{Entry, Tab};
use kajo::preferences::Preferences;
use kajo::workbench::WorkSession;
use kajo::{resolve_worktree, AgentContext, AgentTool, Error, Result, PANE_TOKEN_ENV};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use vte::prelude::*;

#[derive(Clone)]
pub struct Deck {
    pub widget: gtk::Notebook,
    heading: gtk::Label,
    model: Rc<RefCell<model::Deck>>,
    panes: Panes,
    on_focus: PaneFocus,
    on_exit: PaneExit,
    #[cfg(feature = "ghostty-pane")]
    on_open: Rc<Slot<OpenFn>>,
    on_appearance: Appearance,
    preferences: Rc<RefCell<Preferences>>,
    notices: Rc<RefCell<Notices>>,
    /// A pane comes into sight only because another one ended, while you type outside the
    /// terminals, as in the side panel: it leaves the keyboard there.
    quiet: Rc<Cell<bool>>,
}

/// What the status line says about one pane, for as long as that is the open one. What others
/// said there comes back after it.
#[derive(Default)]
struct Notices {
    line: glib::WeakRef<gtk::Label>,
    of: HashMap<PaneId, String>,
    /// The pane whose notice is in the line, the notice, and what was there before.
    shown: Option<(PaneId, String, String)>,
}

impl Notices {
    #[cfg(any(test, feature = "ghostty-pane"))]
    fn set(&mut self, id: PaneId, line: &gtk::Label, text: &str, open: bool) {
        self.line = line.downgrade();
        if text.is_empty() {
            self.of.remove(&id);
        } else {
            self.of.insert(id, text.into());
        }
        if open {
            self.show(id);
        }
    }

    /// This pane is the open one now.
    fn show(&mut self, id: PaneId) {
        let was = self.shown.take();
        let Some(line) = self.line.upgrade() else {
            return;
        };
        let now = line.text();
        let before = match was {
            Some((_, own, before)) if now == own => before,
            _ => now.into(),
        };
        let own = self.of.get(&id);
        line.set_text(own.unwrap_or(&before));
        self.shown = own.map(|own| (id, own.clone(), before));
    }

    /// This pane is closed. Another one need not be open after it.
    fn forget(&mut self, id: PaneId) {
        self.of.remove(&id);
        if self.shown.as_ref().is_some_and(|(shown, ..)| *shown == id) {
            self.show(id);
        }
    }
}

type Panes = Rc<RefCell<Vec<Pane>>>;
/// A callback the window sets once.
type Slot<F> = RefCell<Option<Box<F>>>;
type FocusFn = dyn Fn(&gtk::Widget);
type ExitFn = dyn Fn(&str, Option<u8>);
#[cfg(feature = "ghostty-pane")]
type OpenFn = dyn Fn(PaneId, Place);
/// The last place that a word in a pane led to, and how it was told.
#[cfg(feature = "ghostty-pane")]
type Found = RefCell<Option<(String, Place)>>;
type AppearanceFn = dyn Fn(&Preferences);
type PaneFocus = Rc<Slot<FocusFn>>;
type PaneExit = Rc<Slot<ExitFn>>;
type Appearance = Rc<Slot<AppearanceFn>>;
pub type SourceRoute = (String, Source);

/// What GTK holds for one pane; everything else is in the model.
struct Pane {
    id: PaneId,
    terminal: glib::WeakRef<gtk::Widget>,
    /// The pane's title in its tab, beside its attention mark and close button.
    title: glib::WeakRef<gtk::Label>,
    mark: glib::WeakRef<gtk::Box>,
    close: glib::WeakRef<gtk::Button>,
    /// The shell's process, once VTE reports it.
    child_pid: Rc<Cell<Option<i32>>>,
    /// An agent's process and launch time, for matching Toimija's sessions.
    launcher: Rc<Cell<Option<(i32, u64)>>>,
    /// Owns the shell; dropping it closes the terminal.
    #[cfg(feature = "ghostty-pane")]
    ghostty: Option<kajo_gtk_pane::Pane>,
    /// How far the text of a Ghostty pane is zoomed. VTE keeps its own.
    #[cfg(feature = "ghostty-pane")]
    scale: Cell<f64>,
    /// The host's name for the shell in a lasting pane.
    #[cfg(feature = "ghostty-pane")]
    lasting: Option<String>,
}

/// What draws a new pane.
enum Engine {
    Vte,
    #[cfg(feature = "ghostty-pane")]
    Ghostty,
    /// Ghostty drawing a shell that a host owns, by its handle.
    #[cfg(feature = "ghostty-pane")]
    Lasting(String),
}

impl Engine {
    /// What draws every new pane, as the build says: a first shell, a split, a pane of a
    /// saved workspace and an agent alike.
    const STANDARD: Self = {
        #[cfg(feature = "ghostty-pane")]
        let engine = Self::Ghostty;
        #[cfg(not(feature = "ghostty-pane"))]
        let engine = Self::Vte;
        engine
    };
}

/// What a new pane runs, and where its process is reported.
struct Run {
    id: PaneId,
    cwd: String,
    argv: Vec<String>,
    tokens: [(&'static str, String); 2],
    workspace: String,
    is_agent: bool,
    child_pid: Rc<Cell<Option<i32>>>,
    launcher: Rc<Cell<Option<(i32, u64)>>>,
    status: glib::WeakRef<gtk::Label>,
    /// When its program was started.
    since: Instant,
}

/// A saved workspace resolved off the GTK thread: the shared layout, and
/// the checkout each of its directories belongs to.
pub struct WorkspaceLayout {
    root: String,
    layout: Layout,
    worktrees: HashMap<String, String>,
}

impl WorkspaceLayout {
    // Resolve saved directories off the GTK thread. A surviving split can
    // still open as its own tab if the original first directory is gone.
    pub fn prepare(entry: Entry) -> Result<Self> {
        let root = entry.root.clone();
        let layout = Layout::prepare(entry, |directory| Path::new(directory).is_dir())?;
        let worktrees = layout
            .tabs
            .iter()
            .flat_map(|tab| [Some(&tab.directory), tab.split.as_ref()])
            .flatten()
            .filter_map(|directory| {
                let worktree = resolve_worktree(Path::new(directory)).ok()?;
                Some((directory.clone(), worktree))
            })
            .collect();
        Ok(Self {
            root,
            layout,
            worktrees,
        })
    }

    fn open(&self, directory: &str, split: Option<Split>) -> Open {
        Open {
            directory: directory.to_owned(),
            worktree: self.worktrees.get(directory).cloned(),
            workspace: Some(self.root.clone()),
            agent: None,
            split,
            lasting: false,
        }
    }
}

pub struct SelectedCommit {
    pub terminal: gtk::Widget,
    pub worktree: String,
    pub hash: String,
}

/// A shell with no directory of its own starts at home.
fn home() -> Result<String> {
    env::var("HOME")
        .ok()
        .filter(|home| Path::new(home).is_absolute() && !home.contains('\0'))
        .ok_or_else(|| Error::new("The shell needs an absolute starting directory."))
}

fn tab_name(notebook: &gtk::Notebook, page: &gtk::Widget) -> Option<gtk::Label> {
    notebook.tab_label(page)?.first_child().and_downcast()
}

impl Deck {
    pub fn new(heading: &gtk::Label, preferences: Preferences) -> Self {
        let widget = gtk::Notebook::new();
        widget.set_vexpand(true);
        widget.set_scrollable(true);
        widget.set_show_border(false);
        widget.set_show_tabs(false);
        widget.add_css_class("kajo-tabs");
        let deck = Self {
            widget,
            heading: heading.clone(),
            model: Rc::default(),
            panes: Panes::default(),
            on_focus: Rc::default(),
            on_exit: Rc::default(),
            #[cfg(feature = "ghostty-pane")]
            on_open: Rc::default(),
            on_appearance: Rc::default(),
            preferences: Rc::new(RefCell::new(preferences)),
            notices: Rc::default(),
            quiet: Rc::default(),
        };
        // Showing a tab focuses the pane last focused in it, once it is drawn.
        deck.widget.connect_switch_page({
            let deck = deck.downgrade();
            move |notebook, page, index| {
                let Some(deck) = deck.upgrade() else {
                    return;
                };
                deck.render_at(Some(index));
                let Some(terminal) = deck.page_pane(page) else {
                    return;
                };
                let notebook = notebook.downgrade();
                let page = page.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(page) =
                        page.upgrade()
                            .filter(|page| page.is_mapped())
                            .filter(|page| {
                                notebook.upgrade().is_some_and(|notebook| {
                                    notebook.nth_page(notebook.current_page()).as_ref()
                                        == Some(page)
                                })
                            })
                    {
                        deck.offer_keyboard(&deck.page_pane(&page).unwrap_or(terminal));
                    }
                });
            }
        });
        // The name of a single tab is in the title bar.
        let only = deck.downgrade();
        offer_rename(
            &deck.heading,
            Rc::new(move || {
                if let Some(deck) = only.upgrade() {
                    if let Some(window) = deck.widget.root().and_downcast::<gtk::Window>() {
                        deck.rename_tab(&window);
                    }
                }
            }),
        );
        // A tab dragged to a new place takes that place in the model too.
        deck.widget.connect_page_reordered({
            let deck = deck.downgrade();
            move |_, page, index| {
                if let Some(deck) = deck.upgrade() {
                    if let Some(id) = deck.page_owner(page) {
                        deck.model.borrow_mut().place_tab(id, index as usize);
                    }
                }
            }
        });
        deck
    }

    fn downgrade(&self) -> WeakDeck {
        WeakDeck {
            widget: self.widget.downgrade(),
            heading: self.heading.downgrade(),
            model: Rc::downgrade(&self.model),
            panes: Rc::downgrade(&self.panes),
            on_focus: Rc::downgrade(&self.on_focus),
            on_exit: Rc::downgrade(&self.on_exit),
            #[cfg(feature = "ghostty-pane")]
            on_open: Rc::downgrade(&self.on_open),
            on_appearance: Rc::downgrade(&self.on_appearance),
            preferences: Rc::downgrade(&self.preferences),
            notices: Rc::downgrade(&self.notices),
            quiet: Rc::downgrade(&self.quiet),
        }
    }

    fn id_of(&self, terminal: &gtk::Widget) -> Option<PaneId> {
        self.panes
            .borrow()
            .iter()
            .find(|pane| pane.terminal.upgrade().as_ref() == Some(terminal))
            .map(|pane| pane.id)
    }

    fn terminal_of(&self, id: PaneId) -> Option<gtk::Widget> {
        self.panes
            .borrow()
            .iter()
            .find(|pane| pane.id == id)?
            .terminal
            .upgrade()
    }

    /// The tab's owner for a notebook page.
    fn page_owner(&self, page: &gtk::Widget) -> Option<PaneId> {
        let page = page.downcast_ref::<gtk::Paned>()?;
        let owner = page.start_child()?;
        self.id_of(&owner)
    }

    /// The pane to focus when `page` is shown.
    fn page_pane(&self, page: &gtk::Widget) -> Option<gtk::Widget> {
        let owner = self.page_owner(page)?;
        let preferred = {
            let model = self.model.borrow();
            let tab = model.tab_of(owner)?;
            model.preferred_pane(tab)
        };
        self.terminal_of(preferred)
    }

    fn page_of(&self, id: PaneId) -> Option<gtk::Paned> {
        self.terminal_of(id)?.parent().and_downcast()
    }

    /// Draw the model: each pane's title and attention mark, each tab's
    /// custom name, the heading and whether the tab strip shows.
    fn render(&self) {
        self.render_at(self.widget.current_page());
    }

    /// `render`, with the heading taken from page `current`. `switch-page`
    /// runs before the notebook's current page changes, so it names the page
    /// being switched to.
    fn render_at(&self, current: Option<u32>) {
        let model = self.model.borrow();
        for pane in self.panes.borrow().iter() {
            let Some(state) = model.pane(pane.id) else {
                continue;
            };
            let title = state.status_title();
            if let Some(label) = pane.title.upgrade() {
                if label.text() != title {
                    label.set_text(&title);
                }
                if let Some(row) = label.parent() {
                    set_tooltip(&row, Some(&format!("{title}\n{}", state.directory)));
                }
            }
            if let Some(mark) = pane.mark.upgrade() {
                show_attention(&mark, state.attention().filter(|_| !state.finished));
            }
        }
        let mut split = false;
        for tab in model.tabs() {
            split |= tab.split.is_some();
            let Some(page) = self.page_of(tab.owner) else {
                continue;
            };
            if let Some(name) = tab_name(&self.widget, page.upcast_ref()) {
                let text = tab.name.clone().unwrap_or_default();
                if name.text() != text {
                    name.set_text(&text);
                }
                set_tooltip(&name, tab.name.as_deref());
                name.set_visible(tab.name.is_some());
            }
        }
        let show = self.widget.n_pages() > 1 || split;
        self.widget.set_show_tabs(show);
        self.heading.set_visible(!show);
        let heading = self
            .widget
            .nth_page(current)
            .and_then(|page| self.page_pane(&page))
            .and_then(|terminal| self.id_of(&terminal))
            .and_then(|id| {
                let state = model.pane(id)?;
                Some(
                    model
                        .tab_of(id)
                        .and_then(|tab| tab.name.clone())
                        .unwrap_or_else(|| state.status_title()),
                )
            })
            .unwrap_or_default();
        if self.heading.text() != heading {
            self.heading.set_text(&heading);
        }
    }

    pub fn open_initial(&self, window: &gtk::ApplicationWindow, status: &gtk::Label) -> Result<()> {
        let open = Open {
            directory: home()?,
            ..Open::default()
        };
        self.start(window, open, status, self.shell_args()?, None)
    }

    /// A shell drawn by VTE, to compare with or to go back to.
    #[cfg(feature = "ghostty-pane")]
    pub fn open_vte(&self, window: &gtk::ApplicationWindow, status: &gtk::Label) -> Result<()> {
        self.start_in(
            Engine::Vte,
            window,
            self.inherited(None)?,
            status,
            self.shell_args()?,
            None,
        )
    }

    pub fn open_here(&self, window: &gtk::ApplicationWindow, status: &gtk::Label) -> Result<()> {
        self.start(
            window,
            self.inherited(None)?,
            status,
            self.shell_args()?,
            None,
        )
    }

    /// Focus the most recent live shell of `root`; `worktree` marks it as
    /// working in that checkout.
    pub fn activate_workspace(&self, root: &str, worktree: bool) -> bool {
        self.sync_focus();
        let Some(id) = self.model.borrow().workspace_pane(root) else {
            return false;
        };
        if worktree {
            self.model.borrow_mut().set_worktree(id, root);
        }
        self.terminal_of(id)
            .is_some_and(|terminal| self.activate(&terminal))
    }

    pub fn live_workspace_roots(&self) -> Vec<String> {
        self.model.borrow().live_workspace_roots()
    }

    pub fn previous_workspace(&self) -> Result<()> {
        self.sync_focus();
        let previous = self.model.borrow().previous_workspace_pane();
        if previous
            .and_then(|id| self.terminal_of(id))
            .is_some_and(|terminal| self.activate(&terminal))
        {
            Ok(())
        } else {
            Err(Error::new("No other workspace has a live terminal."))
        }
    }

    pub fn workspace_tabs(&self, root: &str) -> Result<Vec<Tab>> {
        let tabs = self.model.borrow().layout(root, |pane| {
            let terminal = self.terminal_of(pane.id)?;
            self.child_directory(&terminal)?
                .into_os_string()
                .into_string()
                .ok()
        });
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
        self.model.borrow().check_room(&layout.layout)?;
        let argv = self.shell_args()?;
        for tab in &layout.layout.tabs {
            let page = gtk::Paned::new(pane_orientation(tab.stacked));
            page.set_resize_start_child(true);
            page.set_resize_end_child(true);
            self.start(
                window,
                layout.open(&tab.directory, None),
                status,
                argv.clone(),
                Some(page.clone()),
            )?;
            if let Some(split) = &tab.split {
                let side = if tab.stacked {
                    Split::Stacked
                } else {
                    Split::Beside
                };
                self.start(
                    window,
                    layout.open(split, Some(side)),
                    status,
                    argv.clone(),
                    Some(page.clone()),
                )?;
            }
            if let Some(title) = &tab.title {
                if let Some(id) = self.page_owner(page.upcast_ref()) {
                    self.model.borrow_mut().set_tab_name(id, title);
                }
            }
        }
        self.render();
        Ok(layout.layout.skipped)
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
        let side = if stacked {
            Split::Stacked
        } else {
            Split::Beside
        };
        let open = self.inherited(Some(side))?;
        page.set_orientation(pane_orientation(stacked));
        self.start(window, open, status, self.shell_args()?, Some(page))
    }

    pub fn open_agent(
        &self,
        window: &gtk::ApplicationWindow,
        context: &AgentContext,
        tool: AgentTool,
        task: &str,
        status: &gtk::Label,
    ) -> Result<()> {
        let open = Open {
            directory: context.worktree.clone(),
            worktree: Some(context.worktree.clone()),
            workspace: None,
            agent: Some(tool.label().to_owned()),
            split: None,
            lasting: false,
        };
        self.start(window, open, status, tool.launch_args(context, task)?, None)
    }

    /// The program of a new shell, as the settings say.
    pub fn shell(&self) -> Result<String> {
        let settings = self.preferences.borrow();
        match &settings.shell {
            Some(shell) if settings.validate_shell().is_ok() => Ok(shell.clone()),
            _ => login_shell(),
        }
    }

    fn shell_args(&self) -> Result<Vec<String>> {
        Ok(vec![self.shell()?, "-i".into()])
    }

    /// A new shell beside the active one: its live directory, its checkout
    /// while still inside it, and its workspace, as the model decides.
    fn inherited(&self, split: Option<Split>) -> Result<Open> {
        let child = self
            .active()
            .and_then(|terminal| self.child_directory(&terminal))
            .and_then(|path| path.into_os_string().into_string().ok());
        if let Some(active) = self.active().and_then(|terminal| self.id_of(&terminal)) {
            self.model.borrow_mut().activate(active);
        }
        let inherited = self.model.borrow().inherit(child.as_deref());
        Ok(Open {
            directory: match inherited.directory {
                Some(directory) => directory,
                None => home()?,
            },
            worktree: inherited.worktree,
            workspace: inherited.workspace,
            agent: None,
            split,
            lasting: false,
        })
    }

    fn start(
        &self,
        window: &gtk::ApplicationWindow,
        open: Open,
        status: &gtk::Label,
        argv: Vec<String>,
        page: Option<gtk::Paned>,
    ) -> Result<()> {
        self.start_in(Engine::STANDARD, window, open, status, argv, page)
    }

    /// Start a shell for `open`. With `page`, it joins that tab: as its
    /// first pane when the page is empty, otherwise as the split.
    #[allow(deprecated)]
    fn start_in(
        &self,
        engine: Engine,
        window: &gtk::ApplicationWindow,
        open: Open,
        status: &gtk::Label,
        argv: Vec<String>,
        page: Option<gtk::Paned>,
    ) -> Result<()> {
        let joins_split = page
            .as_ref()
            .is_some_and(|page| page.start_child().is_some());
        if joins_split {
            // The model splits its active tab; make that the page's tab.
            if let Some(owner) = page
                .as_ref()
                .and_then(|page| self.page_owner(page.upcast_ref()))
            {
                self.model.borrow_mut().activate(owner);
            }
        }
        let open = Open {
            split: open.split.filter(|_| joins_split),
            ..open
        };
        let cwd = open.directory.clone();
        let is_agent = open.agent.is_some();
        let id = self.model.borrow_mut().open(open)?;
        let (attention_token, pane_token, workspace) = {
            let model = self.model.borrow();
            let pane = model.pane(id).expect("the model just opened this pane");
            (
                pane.attention_token.clone(),
                pane.pane_token.clone(),
                pane.workspace.clone(),
            )
        };
        let run = Run {
            id,
            cwd,
            argv,
            tokens: [
                (ATTENTION_TOKEN_ENV, attention_token),
                (PANE_TOKEN_ENV, pane_token),
            ],
            workspace,
            is_agent,
            child_pid: Rc::default(),
            launcher: Rc::default(),
            status: status.downgrade(),
            since: Instant::now(),
        };
        let (child_pid, launcher) = (run.child_pid.clone(), run.launcher.clone());
        #[cfg(feature = "ghostty-pane")]
        let lasting = match &engine {
            Engine::Lasting(handle) => Some(handle.clone()),
            _ => None,
        };
        #[cfg(feature = "ghostty-pane")]
        let mut ghostty = None;
        let (terminal, waiting): (gtk::Widget, _) = match engine {
            Engine::Vte => (self.vte_screen().upcast(), Some(run)),
            #[cfg(feature = "ghostty-pane")]
            Engine::Ghostty | Engine::Lasting(_) => {
                let opened = match engine {
                    Engine::Lasting(handle) => self.lasting_pane(run, handle),
                    _ => self.ghostty_pane(run),
                };
                let pane = match opened {
                    Ok(pane) => pane,
                    Err(error) => {
                        self.model.borrow_mut().close(id);
                        return Err(error);
                    }
                };
                let screen = pane.widget().clone();
                ghostty = Some(pane);
                (screen, None)
            }
        };

        let label = gtk::Label::new(None);
        fit_tab_label(&label);
        // A request shows a small square; the tab's description carries the words.
        let mark = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        mark.add_css_class("kajo-attention");
        mark.set_valign(gtk::Align::Center);
        mark.set_visible(false);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        row.append(&label);
        row.append(&mark);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some("Close terminal"));
        close.add_css_class("flat");
        row.append(&close);
        let page = page.unwrap_or_else(|| {
            let page = gtk::Paned::new(gtk::Orientation::Horizontal);
            page.set_resize_start_child(true);
            page.set_resize_end_child(true);
            page
        });
        if page.start_child().is_none() {
            page.set_start_child(Some(&terminal));
        } else {
            page.set_end_child(Some(&terminal));
            let extent = if page.orientation() == gtk::Orientation::Horizontal {
                page.width()
            } else {
                page.height()
            };
            if extent > 0 {
                page.set_position(extent / 2);
            }
        }
        self.panes.borrow_mut().push(Pane {
            id,
            terminal: terminal.downgrade(),
            title: label.downgrade(),
            mark: mark.downgrade(),
            close: close.downgrade(),
            child_pid: child_pid.clone(),
            launcher: launcher.clone(),
            #[cfg(feature = "ghostty-pane")]
            ghostty,
            #[cfg(feature = "ghostty-pane")]
            scale: Cell::new(1.0),
            #[cfg(feature = "ghostty-pane")]
            lasting,
        });
        let index = if let Some(index) = self.widget.page_num(&page) {
            if let Some(tabs) = self.widget.tab_label(&page).and_downcast::<gtk::Box>() {
                if let Some(name) = tab_name(&self.widget, page.upcast_ref()) {
                    bind_tab_title(&name, &label);
                }
                tabs.append(&row);
            }
            index
        } else {
            let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let name = gtk::Label::new(None);
            fit_tab_label(&name);
            name.set_visible(false);
            bind_tab_title(&name, &label);
            self.name_on_the_tab(&tabs, &page);
            tabs.append(&name);
            tabs.append(&row);
            let index = self.widget.append_page(&page, Some(&tabs));
            self.widget.set_tab_reorderable(&page, true);
            index
        };
        if let Some(terminal) = terminal.downcast_ref::<vte::Terminal>() {
            terminal.connect_has_focus_notify({
                let deck = self.downgrade();
                move |terminal| {
                    if let Some(deck) = deck.upgrade().filter(|_| terminal.has_focus()) {
                        deck.focused(id, terminal.upcast_ref());
                    }
                }
            });
        } else {
            // The focused widget is inside the pane.
            let focus = gtk::EventControllerFocus::new();
            let deck = self.downgrade();
            focus.connect_enter(move |focus| {
                if let (Some(deck), Some(terminal)) = (deck.upgrade(), focus.widget()) {
                    deck.focused(id, &terminal);
                }
            });
            terminal.add_controller(focus);
        }
        self.widget.set_current_page(Some(index));
        self.render();
        if !palette_has_focus(window.upcast_ref()) {
            gtk::prelude::GtkWindowExt::set_focus(window, Some(&screen::focus_target(&terminal)));
            screen::focus_target(&terminal).grab_focus();
        }
        close.connect_clicked({
            let deck = self.downgrade();
            let window = window.downgrade();
            move |button| {
                let (Some(deck), Some(window)) = (deck.upgrade(), window.upgrade()) else {
                    return;
                };
                let live = deck
                    .model
                    .borrow()
                    .pane(id)
                    .is_some_and(|pane| !pane.finished && !pane.lasting);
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
                        deck.close_pane(id);
                    } else {
                        button.set_sensitive(true);
                        if let Some(terminal) = deck.terminal_of(id) {
                            screen::focus_target(&terminal).grab_focus();
                        }
                    }
                });
            }
        });
        if let (Some(run), Some(terminal)) = (waiting, terminal.downcast_ref::<vte::Terminal>()) {
            self.run_vte(terminal, run);
        }
        Ok(())
    }

    fn vte_screen(&self) -> vte::Terminal {
        let terminal = vte::Terminal::new();
        terminal_settings::apply(&terminal, &self.preferences.borrow());
        terminal.add_css_class("kajo-screen");
        terminal.set_mouse_autohide(true);
        terminal.set_scroll_on_output(false);
        terminal.set_scroll_on_keystroke(true);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let native_terminal = terminal.downgrade();
        keys.connect_key_pressed(move |_, key, code, modifiers| {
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
            match crate::palette::latin(key, code, modifiers) {
                gdk::Key::c | gdk::Key::C => terminal.copy_clipboard_format(vte::Format::Text),
                gdk::Key::v | gdk::Key::V => terminal.paste_clipboard(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        terminal.add_controller(keys);
        terminal
    }

    fn run_vte(&self, terminal: &vte::Terminal, run: Run) {
        let Run {
            id,
            cwd,
            argv,
            tokens,
            workspace,
            is_agent,
            child_pid,
            launcher,
            status,
            since,
        } = run;
        terminal.connect_window_title_changed({
            let deck = self.downgrade();
            move |terminal| {
                if let Some(deck) = deck.upgrade() {
                    deck.titled(id, &terminal.window_title().unwrap_or_default());
                }
            }
        });
        terminal.connect_bell({
            let deck = self.downgrade();
            move |_| {
                if let Some(deck) = deck.upgrade() {
                    deck.rang(id);
                }
            }
        });
        terminal.connect_child_exited({
            let deck = self.downgrade();
            move |terminal, status| {
                if let Some(deck) = deck.upgrade() {
                    terminal.set_input_enabled(false);
                    let code = libc::WIFEXITED(status)
                        .then(|| libc::WEXITSTATUS(status))
                        .and_then(|code| u8::try_from(code).ok());
                    deck.exited(id, &workspace, code, since);
                }
            }
        });
        let program = argv[0].clone();
        let [first, second] = tokens.map(|(name, value)| format!("{name}={value}"));
        let assignments = [
            &first,
            &second,
            "TERM_PROGRAM=Kajo",
            concat!("TERM_PROGRAM_VERSION=", env!("CARGO_PKG_VERSION")),
        ];
        let launched_at = seconds_now();
        let deck = self.downgrade();
        let terminal_ref = terminal.downgrade();
        terminal.spawn_async(
            vte::PtyFlags::DEFAULT,
            Some(&cwd),
            &argv.iter().map(String::as_str).collect::<Vec<_>>(),
            &assignments,
            glib::SpawnFlags::SEARCH_PATH,
            || {},
            5_000,
            None::<&gio::Cancellable>,
            move |result| {
                let Some(deck) = deck.upgrade() else {
                    return;
                };
                let running = deck
                    .model
                    .borrow()
                    .pane(id)
                    .is_some_and(|pane| !pane.finished);
                match result {
                    Ok(pid) if running => {
                        child_pid.set(Some(pid.0));
                        if is_agent {
                            launcher.set(launched_at.map(|time| (pid.0, time)));
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        deck.model.borrow_mut().failed(id);
                        if let Some(terminal) = terminal_ref.upgrade() {
                            terminal.set_input_enabled(false);
                        }
                        deck.render();
                        if let Some(status) = status.upgrade() {
                            status.set_text(&format!("Could not start {program}: {error}"));
                        }
                    }
                }
            },
        );
    }

    pub fn selected_text(&self, terminal: &gtk::Widget) -> Option<String> {
        #[cfg(feature = "ghostty-pane")]
        if let Some(id) = self.id_of(terminal) {
            let panes = self.panes.borrow();
            let pane = panes.iter().find(|pane| pane.id == id);
            if let Some(ghostty) = pane.and_then(|pane| pane.ghostty.as_ref()) {
                return ghostty.selected_text();
            }
        }
        screen::selected_text(terminal).map(Into::into)
    }

    /// Searches a pane that VTE does not draw.
    pub fn searcher(&self, terminal: &gtk::Widget) -> Option<Box<crate::terminal_find::Search>> {
        #[cfg(feature = "ghostty-pane")]
        if !terminal.is::<vte::Terminal>() {
            let (deck, id) = (self.downgrade(), self.id_of(terminal)?);
            return Some(Box::new(move |query, found| {
                let Some(deck) = deck.upgrade() else {
                    return false;
                };
                let panes = deck.panes.borrow();
                let pane = panes.iter().find(|pane| pane.id == id);
                let Some(pane) = pane.and_then(|pane| pane.ghostty.as_ref()) else {
                    return false;
                };
                match query {
                    Some((text, up)) => pane.find(text, up, move |matches| {
                        found(&match (matches.at, matches.total) {
                            (_, 0) => "No matches".into(),
                            (at, total) if matches.more => format!("{at} of {total}+"),
                            (at, total) => format!("{at} of {total}"),
                        })
                    }),
                    None => {
                        pane.stop_find();
                        true
                    }
                }
            }));
        }
        let _ = terminal;
        None
    }

    /// Find out what a word in a pane is, off the main thread, and tell the pane.
    #[cfg(feature = "ghostty-pane")]
    fn look_up(&self, id: PaneId, word: String, shell: Option<i32>, found: Rc<Found>) {
        let deck = self.downgrade();
        glib::spawn_future_local(async move {
            let text = word.clone();
            let place = gio::spawn_blocking(move || {
                let shell = shell.filter(|shell| !places::elsewhere(*shell))?;
                let directory = std::fs::read_link(format!("/proc/{shell}/cwd")).ok()?;
                places::find(&text, &directory, env::home_dir().as_deref())
            });
            let place = place.await.ok().flatten();
            let Some(deck) = deck.upgrade() else {
                return;
            };
            let told = place.as_ref().map(|(told, _)| told.clone());
            let panes = deck.panes.borrow();
            if let Some(pane) = panes.iter().find(|pane| pane.id == id) {
                if let Some(pane) = &pane.ghostty {
                    if pane.leads(&word, told) {
                        found.replace(place);
                    }
                }
            }
        });
    }

    /// Start a shell drawn by Ghostty.
    #[cfg(feature = "ghostty-pane")]
    fn ghostty_pane(&self, run: Run) -> Result<kajo_gtk_pane::Pane> {
        use kajo_gtk_pane::{Event, Pane, Source};
        let mut command = std::process::Command::new(&run.argv[0]);
        command
            .args(&run.argv[1..])
            .current_dir(&run.cwd)
            .env("PWD", &run.cwd)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            // Else a program sees the terminal that Kajo was started from.
            .env("TERM_PROGRAM", "Kajo")
            .env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"))
            .env_remove("VTE_VERSION")
            .envs(run.tokens);
        let deck = self.downgrade();
        let (id, program) = (run.id, run.argv[0].clone());
        let launched_at = seconds_now().filter(|_| run.is_agent);
        let look = terminal_settings::look(&self.preferences.borrow());
        let found = Rc::<Found>::default();
        let pane = Pane::open(Source::Shell(command), look, move |event| {
            let Some(deck) = deck.upgrade() else {
                return;
            };
            match event {
                Event::Started(pid) => {
                    let pid = i32::try_from(pid).ok();
                    run.child_pid.set(pid);
                    run.launcher.set(pid.zip(launched_at));
                }
                Event::Title(title) => deck.titled(id, &title),
                Event::Bell => deck.rang(id),
                Event::Exited(code) => deck.exited(id, &run.workspace, code, run.since),
                Event::Finished => {
                    let started = run.child_pid.get().is_some();
                    let live = deck
                        .model
                        .borrow()
                        .pane(id)
                        .is_some_and(|pane| !pane.finished);
                    if live && started {
                        deck.exited(id, &run.workspace, None, run.since);
                    } else if live {
                        deck.model.borrow_mut().failed(id);
                        deck.render();
                        if let Some(status) = run.status.upgrade() {
                            status.set_text(&format!("Could not start {program}."));
                        }
                    }
                }
                Event::Word(word) => deck.look_up(id, word, run.child_pid.get(), found.clone()),
                Event::Open(target) => {
                    let place = (found.borrow().as_ref())
                        .filter(|(told, _)| *told == target)
                        .map(|(_, place)| place.clone());
                    if let Some(place) = place {
                        if let Some(open) = deck.on_open.borrow().as_ref() {
                            open(id, place);
                        }
                        return;
                    }
                    if let (Err(error), Some(status)) = (open_web(&target), run.status.upgrade()) {
                        status.set_text(&error);
                    }
                }
                // Only `lasting_pane` gets these.
                Event::Shell(_)
                | Event::Hosted
                | Event::ReadOnly
                | Event::Again
                | Event::Refused(_)
                | Event::Unsure
                | Event::Ended
                | Event::Detach => (),
            }
        })
        .map_err(|error| Error::new(format!("Could not open a Ghostty pane: {error}")))?;
        pane.set_scrollback_lines(self.preferences.borrow().scrollback_lines);
        screen::dress(&pane, &self.preferences.borrow(), 1.0);
        pane.widget().add_css_class("kajo-screen");
        Ok(pane)
    }

    /// Draw a shell that a host owns. Closing the pane only lets go of it.
    #[cfg(feature = "ghostty-pane")]
    fn lasting_pane(&self, run: Run, handle: String) -> Result<kajo_gtk_pane::Pane> {
        use kajo_gtk_pane::{Event, Pane, Source};
        let deck = self.downgrade();
        let id = run.id;
        // When its screen was first here.
        let joined = Cell::new(None);
        let source = Source::Attached(handle.clone());
        let look = terminal_settings::look(&self.preferences.borrow());
        let pane = Pane::open(source, look, move |event| {
            let Some(deck) = deck.upgrade() else {
                return;
            };
            // Who has control, while this tab is the open one.
            let notice = |text: &str| {
                if let Some(status) = run.status.upgrade() {
                    let open = deck.active_id() == Some(id);
                    (deck.notices.borrow_mut()).set(id, &status, text, open);
                }
            };
            match event {
                Event::Hosted => {
                    joined.set(joined.get().or_else(|| Some(Instant::now())));
                    notice("");
                }
                Event::ReadOnly => {
                    joined.set(joined.get().or_else(|| Some(Instant::now())));
                    notice("Another device or window has control. Press Enter twice to take over.");
                }
                Event::Again => notice("Press Enter once more to take over."),
                Event::Refused(why) => notice(&format!("Could not take over: {why}.")),
                Event::Unsure => notice(
                    "Your last input may have arrived only in part. Check the line, then press Enter twice to go on.",
                ),
                Event::Ended => {
                    notice("");
                    // One that had ended before was opened to read its last screen.
                    let since = joined.get().unwrap_or_else(Instant::now);
                    joined.set(Some(since));
                    deck.exited(id, &run.workspace, None, since);
                    // The tab closes, or keeps the last screen: the host need not.
                    let handle = handle.clone();
                    std::thread::spawn(move || {
                        let _ = kajo::lasting::host()
                            .and_then(|host| kajo::lasting::forget(&host, &handle));
                    });
                }
                Event::Detach => {
                    // A pane must not be dropped inside its own callback.
                    glib::idle_add_local_once(move || deck.close_pane(id));
                }
                Event::Finished => {
                    let live = {
                        let model = deck.model.borrow();
                        model.pane(id).is_some_and(|pane| !pane.finished)
                    };
                    notice("");
                    // Nobody says any more when it ends, and its number can then be another's.
                    run.child_pid.set(None);
                    if live {
                        deck.model.borrow_mut().failed(id);
                        deck.render();
                        if let Some(status) = run.status.upgrade() {
                            status.set_text(if joined.get().is_some() {
                                "Lost the lasting shell. It may still be running: try Open Lasting Shell."
                            } else {
                                "Could not open the lasting shell."
                            });
                        }
                    }
                }
                Event::Title(title) => deck.titled(id, &title),
                Event::Bell => deck.rang(id),
                // For its directory. The host owns it, and nothing here ends it.
                Event::Shell(pid) => {
                    run.child_pid.set(pid.and_then(|pid| i32::try_from(pid).ok()));
                }
                Event::Started(_) | Event::Exited(_) | Event::Word(_) | Event::Open(_) => (),
            }
        })
        .map_err(|error| Error::new(format!("Could not open a lasting shell: {error}")))?;
        screen::dress(&pane, &self.preferences.borrow(), 1.0);
        pane.widget().add_css_class("kajo-screen");
        Ok(pane)
    }

    /// Show the tab that already has this lasting shell, if one does.
    #[cfg(feature = "ghostty-pane")]
    pub fn show_lasting(&self, handle: &str) -> bool {
        let terminal = self
            .panes
            .borrow()
            .iter()
            .filter(|pane| pane.lasting.as_deref() == Some(handle))
            .find(|pane| {
                let model = self.model.borrow();
                model.pane(pane.id).is_some_and(|pane| !pane.finished)
            })
            .and_then(|pane| pane.terminal.upgrade());
        if let Some(terminal) = &terminal {
            self.activate(terminal);
        }
        terminal.is_some()
    }

    /// Where a new shell starts: as the active pane, or at home.
    #[cfg(feature = "ghostty-pane")]
    pub fn here(&self) -> Result<Open> {
        self.inherited(None)
    }

    #[cfg(feature = "ghostty-pane")]
    pub fn open_lasting(
        &self,
        window: &gtk::ApplicationWindow,
        status: &gtk::Label,
        (handle, name): (String, &str),
        open: Open,
    ) -> Result<()> {
        let open = Open {
            lasting: true,
            ..open
        };
        let engine = Engine::Lasting(handle.clone());
        self.start_in(engine, window, open, status, Vec::new(), None)?;
        let id = self
            .panes
            .borrow()
            .iter()
            .find(|pane| pane.lasting.as_deref() == Some(&*handle))
            .map(|pane| pane.id);
        if let Some(id) = id {
            self.titled(id, name);
        }
        Ok(())
    }

    fn focused(&self, id: PaneId, terminal: &gtk::Widget) {
        self.model.borrow_mut().activate(id);
        self.render();
        self.notices.borrow_mut().show(id);
        if let Some(callback) = self.on_focus.borrow().as_ref() {
            callback(terminal);
        };
    }

    fn titled(&self, id: PaneId, title: &str) {
        let changed = {
            let mut model = self.model.borrow_mut();
            model.pane(id).is_some_and(|pane| !pane.finished) && model.set_program_title(id, title)
        };
        if changed {
            self.render();
        }
    }

    /// The terminal bell rang. The model decides whether that marks the tab.
    fn rang(&self, id: PaneId) {
        let marked = self.model.borrow_mut().bell(id);
        if marked {
            self.render();
        }
    }

    /// A program ended that started at `since`. The model decides whether its pane closes.
    fn exited(&self, id: PaneId, workspace: &str, code: Option<u8>, since: Instant) {
        let observed = self
            .model
            .borrow()
            .pane(id)
            .is_some_and(|pane| !pane.finished);
        if let Some(pane) = self.panes.borrow().iter().find(|pane| pane.id == id) {
            pane.launcher.set(None);
            pane.child_pid.set(None);
        }
        let closes = self.model.borrow_mut().ended(id, code, since.elapsed());
        if closes {
            // A pane must not be dropped inside its own callback.
            let deck = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(deck) = deck.upgrade() {
                    deck.close_ended(id);
                }
            });
        } else {
            self.render();
        }
        if observed {
            if let Some(report) = self.on_exit.borrow().as_ref() {
                report(workspace, code);
            }
        }
    }

    fn close_button(&self, id: PaneId) -> Option<gtk::Button> {
        self.panes
            .borrow()
            .iter()
            .find(|pane| pane.id == id)?
            .close
            .upgrade()
    }

    /// Close a pane whose program ended. The next pane takes the keyboard only from it.
    fn close_ended(&self, id: PaneId) {
        let window = self.widget.root().and_downcast::<gtk::Window>();
        let focus = window.and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
        let here = focus.is_none_or(|focus| {
            // The find bar lies over the panes, beside the notebook, and goes with its pane.
            let over = self.active_id() == Some(id)
                && (self.widget.parent()).is_none_or(|panes| focus.is_ancestor(&panes));
            // The other half of a split can lose the keyboard when it moves over.
            over || self.pane_around(&focus).is_some()
        });
        self.quiet.set(!here);
        self.close_pane(id);
        // After the switch to the next tab, which offers it the keyboard when idle.
        let quiet = self.quiet.clone();
        glib::idle_add_local_once(move || quiet.set(false));
    }

    /// Remove a pane: the model decides which pane takes focus, and the
    /// tab keeps its place when its other pane remains.
    fn close_pane(&self, id: PaneId) {
        let Some(terminal) = self.terminal_of(id) else {
            return;
        };
        let close = self.close_button(id);
        let next = self.model.borrow_mut().close(id);
        self.panes.borrow_mut().retain(|pane| pane.id != id);
        self.notices.borrow_mut().forget(id);
        if let Some(page) = terminal.parent().and_downcast::<gtk::Paned>() {
            if let Some(row) = close
                .and_then(|button| button.parent())
                .and_downcast::<gtk::Box>()
            {
                if let Some(tabs) = row.parent().and_downcast::<gtk::Box>() {
                    tabs.remove(&row);
                }
            }
            if page.start_child().as_ref() == Some(&terminal) {
                page.set_start_child(gtk::Widget::NONE);
                if let Some(peer) = page.end_child() {
                    page.set_end_child(gtk::Widget::NONE);
                    page.set_start_child(Some(&peer));
                }
            } else {
                page.set_end_child(gtk::Widget::NONE);
            }
            if page.start_child().is_none() {
                self.widget.remove_page(self.widget.page_num(&page));
            } else if next.is_none() && self.widget.page_num(&page) == self.widget.current_page() {
                // Closing the inactive half keeps the model's active pane,
                // but clicking × took GTK focus away from its terminal.
                self.focus();
            }
        }
        if let Some(next) = next.and_then(|next| self.terminal_of(next)) {
            self.activate(&next);
        }
        self.render();
    }

    fn pane_around(&self, focus: &gtk::Widget) -> Option<gtk::Widget> {
        self.panes
            .borrow()
            .iter()
            .filter_map(|pane| pane.terminal.upgrade())
            .find(|terminal| terminal == focus || focus.is_ancestor(terminal))
    }

    pub fn active(&self) -> Option<gtk::Widget> {
        let page = self.widget.nth_page(self.widget.current_page())?;
        let focus = self
            .widget
            .root()
            .and_downcast::<gtk::Window>()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
        // A pane can hold the focused widget rather than be it.
        focus
            .and_then(|focus| self.pane_around(&focus))
            .filter(|terminal| terminal.parent().as_ref() == Some(&page))
            .or_else(|| self.page_pane(&page))
    }

    fn active_id(&self) -> Option<PaneId> {
        self.id_of(&self.active()?)
    }

    /// A double click on a tab asks for its name, and a right click offers to.
    fn name_on_the_tab(&self, tab: &gtk::Box, page: &gtk::Paned) {
        let (deck, page) = (self.downgrade(), page.downgrade());
        let rename: Rc<dyn Fn()> = Rc::new(move || {
            let (Some(deck), Some(page)) = (deck.upgrade(), page.upgrade()) else {
                return;
            };
            let id = deck.page_owner(page.upcast_ref());
            let window = page.root().and_downcast::<gtk::Window>();
            if let (Some(id), Some(window)) = (id, window) {
                deck.rename_tab_of(&window, id);
            }
        });
        let double = gtk::GestureClick::new();
        double.set_button(1);
        double.connect_released({
            let rename = rename.clone();
            move |_, presses, _, _| {
                if presses == 2 {
                    rename();
                }
            }
        });
        tab.add_controller(double);
        offer_rename(tab, rename);
    }

    /// Tell the model which pane GTK has focused, before asking it a
    /// question that depends on focus.
    fn sync_focus(&self) {
        if let Some(active) = self.active_id() {
            self.model.borrow_mut().activate(active);
        }
    }

    #[allow(deprecated)]
    pub fn rename_tab(&self, window: &gtk::Window) {
        if let Some(id) = self.active_id() {
            self.rename_tab_of(window, id);
        }
    }

    #[allow(deprecated)]
    fn rename_tab_of(&self, window: &gtk::Window, id: PaneId) {
        let current = self
            .model
            .borrow()
            .tab_of(id)
            .and_then(|tab| tab.name.clone())
            .unwrap_or_default();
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
            .text(current)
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
            if response == gtk::ResponseType::Accept
                && deck.model.borrow_mut().set_tab_name(id, &field.text())
            {
                deck.render();
            }
            dialog.close();
            glib::idle_add_local_once(move || deck.focus());
        });
    }

    pub fn on_pane_focus(&self, callback: impl Fn(&gtk::Widget) + 'static) {
        self.on_focus.replace(Some(Box::new(callback)));
    }

    /// Someone clicked on a file, a folder or a commit in the output of a pane.
    #[cfg(feature = "ghostty-pane")]
    pub fn on_pane_open(&self, callback: impl Fn(PaneId, Place) + 'static) {
        self.on_open.replace(Some(Box::new(callback)));
    }

    pub fn on_pane_exit(&self, callback: impl Fn(&str, Option<u8>) + 'static) {
        self.on_exit.replace(Some(Box::new(callback)));
    }

    /// The terminal a publication's pane token names.
    pub fn pane(&self, token: &str) -> Option<gtk::Widget> {
        let id = self.model.borrow().pane_by_token(token)?.id;
        self.terminal_of(id)
    }

    /// The pane `terminal` is, while it is open.
    pub fn pane_id(&self, terminal: &gtk::Widget) -> Option<PaneId> {
        self.id_of(terminal)
    }

    /// Ask the shared model a question that may depend on which pane has focus.
    pub fn ask<T>(&self, question: impl FnOnce(&model::Deck) -> T) -> T {
        self.sync_focus();
        question(&self.model.borrow())
    }

    /// Go to a pane by its ID. `false` when it has closed.
    pub fn activate_pane(&self, id: PaneId) -> bool {
        self.terminal_of(id)
            .is_some_and(|terminal| self.activate(&terminal))
    }

    pub fn activate(&self, terminal: &gtk::Widget) -> bool {
        let Some(id) = self.id_of(terminal) else {
            return false;
        };
        let Some(index) = terminal
            .parent()
            .and_then(|page| self.widget.page_num(&page))
        else {
            return false;
        };
        self.model.borrow_mut().activate(id);
        self.widget.set_current_page(Some(index));
        if !self.quiet.get() {
            if let Some(window) = self.widget.root().and_downcast::<gtk::Window>() {
                let target = screen::focus_target(terminal);
                gtk::prelude::GtkWindowExt::set_focus(&window, Some(&target));
            }
            screen::focus_target(terminal).grab_focus();
        }
        self.render();
        true
    }

    pub fn focus_other(&self) {
        if let Some(active) = self.active_id() {
            self.model.borrow_mut().activate(active);
        }
        let other = self.model.borrow().other_pane();
        if let Some(other) = other.and_then(|id| self.terminal_of(id)) {
            self.activate(&other);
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
        let Some(id) = self.active_id() else {
            return;
        };
        if let Some(button) = self.close_button(id) {
            button.emit_clicked();
        }
    }

    pub fn is_active(&self, terminal: &gtk::Widget) -> bool {
        self.active().as_ref() == Some(terminal)
    }

    pub fn focus(&self) {
        if let Some(terminal) = self.active() {
            self.offer_keyboard(&terminal);
        }
    }

    /// The pane gets the keyboard, unless the palette has it.
    fn offer_keyboard(&self, terminal: &gtk::Widget) {
        let window = self.widget.root().and_downcast::<gtk::Window>();
        if !self.quiet.get() && !window.is_some_and(|window| palette_has_focus(&window)) {
            screen::focus_target(terminal).grab_focus();
        }
    }

    pub fn has_live_sessions(&self) -> bool {
        self.model.borrow().has_live_panes()
    }

    pub fn stop_observing_exits(&self) {
        self.on_exit.borrow_mut().take();
        #[cfg(feature = "ghostty-pane")]
        self.on_open.borrow_mut().take();
    }

    pub fn cycle(&self, forward: bool) {
        if let Some(active) = self.active_id() {
            self.model.borrow_mut().activate(active);
        }
        let next = self.model.borrow().cycle(forward);
        // Focus the new tab now rather than in the switch handler's idle
        // callback, so keys typed right after the switch reach it.
        if let Some(terminal) = next.and_then(|id| self.terminal_of(id)) {
            self.activate(&terminal);
        }
    }

    pub fn move_tab(&self, offset: i32) {
        let Some(active) = self.active_id() else {
            return;
        };
        let Some(page) = self.page_of(active) else {
            return;
        };
        let moved = {
            let mut model = self.model.borrow_mut();
            model.activate(active);
            model.move_tab(offset as isize)
        };
        if moved {
            let index = self
                .model
                .borrow()
                .tabs()
                .iter()
                .position(|tab| tab.owner == active || tab.split == Some(active));
            self.widget
                .reorder_child(&page, index.map(|index| index as u32));
            self.focus();
        }
    }

    pub fn zoom(&self, step: Option<i32>) {
        let Some(terminal) = self.active() else {
            return;
        };
        let preferences = self.preferences.borrow();
        #[cfg(feature = "ghostty-pane")]
        if let Some(id) = self.id_of(&terminal) {
            let panes = self.panes.borrow();
            let pane = panes.iter().find(|pane| pane.id == id);
            if let Some((pane, ghostty)) =
                pane.and_then(|pane| Some((pane, pane.ghostty.as_ref()?)))
            {
                let scale = screen::zoomed(pane.scale.get(), preferences.font_size, step);
                pane.scale.set(scale);
                screen::dress(ghostty, &preferences, scale);
                return;
            }
        }
        screen::zoom(&terminal, preferences.font_size, step);
    }

    pub fn preferences(&self) -> Preferences {
        self.preferences.borrow().clone()
    }

    pub fn set_preferences(&self, preferences: Preferences) {
        for pane in self.panes.borrow().iter() {
            if let Some(terminal) = pane.terminal.upgrade() {
                screen::apply(&terminal, &preferences);
            }
            #[cfg(feature = "ghostty-pane")]
            if let Some(ghostty) = &pane.ghostty {
                ghostty.set_scrollback_lines(preferences.scrollback_lines);
                let scale = screen::zoomed(pane.scale.get(), preferences.font_size, Some(0));
                pane.scale.set(scale);
                screen::dress(ghostty, &preferences, scale);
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
        let route = self.model.borrow_mut().note_attention(signal, receipt)?;
        self.render();
        Ok(route)
    }

    pub fn attention_route(&self, signal: &AttentionSignal, receipt: &str) -> Result<SourceRoute> {
        self.model.borrow().attention_route(signal, receipt)
    }

    pub fn dismiss_attention(&self, workspace: &str, source: &Source) {
        self.model.borrow_mut().dismiss_attention(workspace, source);
        self.render();
    }

    pub fn next_attention(&self) -> Option<String> {
        let (id, reason) = self.model.borrow_mut().next_attention()?;
        self.render();
        let terminal = self.terminal_of(id)?;
        self.activate(&terminal).then_some(reason)
    }

    pub fn worktree_paths(&self) -> Vec<String> {
        self.model
            .borrow()
            .panes()
            .iter()
            .filter_map(|pane| pane.worktree.clone())
            .collect()
    }

    pub fn session_tab(&self, row: &WorkSession) -> Option<gtk::Widget> {
        if row.pid <= 0 || row.liveness != "active" || row.pid_check != "alive" {
            return None;
        }
        let model = self.model.borrow();
        self.panes.borrow().iter().find_map(|pane| {
            let (pid, launched_at) = pane.launcher.get()?;
            let terminal = pane.terminal.upgrade()?;
            (pid == row.pid
                && launched_at <= row.started_at
                && model.pane(pane.id)?.worktree.as_deref() == Some(row.worktree.as_str())
                && terminal.parent().is_some())
            .then_some(terminal)
        })
    }

    pub fn jump_to_session(&self, row: &WorkSession) -> bool {
        self.session_tab(row)
            .is_some_and(|terminal| self.activate(&terminal))
    }

    pub fn active_worktree(&self) -> Result<(gtk::Widget, String)> {
        let terminal = self
            .active()
            .ok_or_else(|| Error::new("Open a terminal in a registered worktree."))?;
        let worktree = self
            .id_of(&terminal)
            .and_then(|id| self.model.borrow().pane(id)?.worktree.clone())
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

    fn source_route(&self, terminal: &gtk::Widget) -> Option<SourceRoute> {
        // A child can publish using its pane token before VTE delivers the
        // spawn callback. Require an attached, accepting pane here; only
        // live navigation needs the PID reported by that callback.
        terminal.parent()?;
        let id = self.id_of(terminal)?;
        let model = self.model.borrow();
        let pane = model.pane(id).filter(|pane| !pane.finished)?;
        Some((
            pane.workspace.clone(),
            Source {
                terminal: pane.source_id.clone(),
                receipt: None,
            },
        ))
    }

    /// The live shells of `workspace`, most recently focused first, with
    /// their source IDs and the titles Return shows.
    pub fn live_workspace_panes(&self, workspace: &str) -> Vec<(gtk::Widget, String, String)> {
        let model = self.model.borrow();
        model
            .live_panes()
            .filter(|pane| pane.workspace == workspace)
            .filter_map(|pane| {
                let started = self
                    .panes
                    .borrow()
                    .iter()
                    .any(|widgets| widgets.id == pane.id && widgets.child_pid.get().is_some());
                if !started {
                    return None;
                }
                let terminal = self.terminal_of(pane.id)?;
                let title = model.return_title(pane.id)?;
                Some((terminal, pane.source_id.clone(), title))
            })
            .collect()
    }

    pub fn focus_live_workspace_pane(&self, terminal: &gtk::Widget, workspace: &str) -> bool {
        self.workspace_for(terminal, true).as_deref() == Some(workspace) && self.activate(terminal)
    }

    /// The workspace of `terminal`; with `live`, only once its shell has started.
    fn workspace_for(&self, terminal: &gtk::Widget, live: bool) -> Option<String> {
        let started = self.panes.borrow().iter().find_map(|pane| {
            (pane.terminal.upgrade().as_ref() == Some(terminal))
                .then(|| (pane.id, pane.child_pid.get().is_some()))
        });
        let (id, started) = started?;
        if live && !started {
            return None;
        }
        Some(self.model.borrow().pane(id)?.workspace.clone())
    }

    /// Working directories of live shells from /proc (never OSC 7): the
    /// active pane first, then the others, most recently focused first.
    pub fn live_directories(&self) -> Vec<String> {
        let active = self.active();
        let order: Vec<PaneId> = self
            .model
            .borrow()
            .live_panes()
            .map(|pane| pane.id)
            .collect();
        let others: Vec<_> = order
            .into_iter()
            .filter_map(|id| self.terminal_of(id))
            .filter(|terminal| Some(terminal) != active.as_ref())
            .collect();
        active
            .into_iter()
            .chain(others)
            .filter_map(|terminal| self.child_directory(&terminal))
            .filter_map(|path| path.into_os_string().into_string().ok())
            .collect()
    }

    pub fn child_directory(&self, terminal: &gtk::Widget) -> Option<PathBuf> {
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

    pub fn live_agent_directories(&self) -> Vec<String> {
        self.model
            .borrow()
            .live_panes()
            .filter(|pane| pane.agent.is_some())
            .filter_map(|pane| self.terminal_of(pane.id))
            .filter_map(|terminal| self.child_directory(&terminal))
            .filter_map(|path| path.into_os_string().into_string().ok())
            .collect()
    }

    pub fn selected_commit(&self) -> Result<SelectedCommit> {
        let (terminal, worktree) = self.active_worktree()?;
        let selection = self
            .selected_text(&terminal)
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

/// A `Deck` handle that does not keep the deck alive, for signal handlers
/// on widgets the deck owns.
struct WeakDeck {
    widget: glib::WeakRef<gtk::Notebook>,
    heading: glib::WeakRef<gtk::Label>,
    model: std::rc::Weak<RefCell<model::Deck>>,
    panes: std::rc::Weak<RefCell<Vec<Pane>>>,
    on_focus: std::rc::Weak<Slot<FocusFn>>,
    on_exit: std::rc::Weak<Slot<ExitFn>>,
    #[cfg(feature = "ghostty-pane")]
    on_open: std::rc::Weak<Slot<OpenFn>>,
    on_appearance: std::rc::Weak<Slot<AppearanceFn>>,
    preferences: std::rc::Weak<RefCell<Preferences>>,
    notices: std::rc::Weak<RefCell<Notices>>,
    quiet: std::rc::Weak<Cell<bool>>,
}

impl WeakDeck {
    fn upgrade(&self) -> Option<Deck> {
        Some(Deck {
            widget: self.widget.upgrade()?,
            heading: self.heading.upgrade()?,
            model: self.model.upgrade()?,
            panes: self.panes.upgrade()?,
            on_focus: self.on_focus.upgrade()?,
            on_exit: self.on_exit.upgrade()?,
            #[cfg(feature = "ghostty-pane")]
            on_open: self.on_open.upgrade()?,
            on_appearance: self.on_appearance.upgrade()?,
            preferences: self.preferences.upgrade()?,
            notices: self.notices.upgrade()?,
            quiet: self.quiet.upgrade()?,
        })
    }
}

/// Set a tooltip only if it changes. On X11 GTK asks the server four questions
/// for each one it sets, and the tab strip is brought up to date at every prompt.
fn set_tooltip(widget: &impl IsA<gtk::Widget>, text: Option<&str>) {
    if widget.tooltip_text().as_deref() != text {
        widget.set_tooltip_text(text);
    }
}

/// Show or clear a tab's attention square. Colour is never the only cue:
/// the square is a shape, its tooltip says what asked, and the tab carries the
/// same words for assistive tools.
fn show_attention(mark: &gtk::Box, reason: Option<&str>) {
    mark.set_visible(reason.is_some());
    set_tooltip(mark, reason);
    if let Some(tab) = mark.parent() {
        if let Some(reason) = reason {
            let words = format!("Needs attention: {reason}");
            tab.update_property(&[gtk::accessible::Property::Description(&words)]);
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

/// A right click on a tab's name offers to change it.
fn offer_rename(widget: &impl IsA<gtk::Widget>, rename: Rc<dyn Fn()>) {
    let right = gtk::GestureClick::new();
    right.set_button(3);
    right.connect_pressed(move |gesture, _, x, y| {
        let Some(widget) = gesture.widget() else {
            return;
        };
        gesture.set_state(gtk::EventSequenceState::Claimed);
        let action = gio::SimpleAction::new("rename", None);
        let rename = rename.clone();
        action.connect_activate(move |_, _| rename());
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&action);
        let items = gio::Menu::new();
        items.append(Some("_Rename Tab…"), Some("tab.rename"));
        let menu = gtk::PopoverMenu::from_model(Some(&items));
        menu.insert_action_group("tab", Some(&actions));
        menu.set_has_arrow(false);
        menu.set_halign(gtk::Align::Start);
        menu.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        menu.set_parent(&widget);
        // Its choice runs after this, and needs it to be there.
        menu.connect_closed(|menu| {
            let menu = menu.clone();
            glib::idle_add_local_once(move || menu.unparent());
        });
        menu.popup();
    });
    widget.add_controller(right);
}

/// GTK gives notebook tabs their minimum width, which for an ellipsized
/// label is a lone "…". Ask for the title's own width, up to a limit.
fn fit_tab_label(label: &gtk::Label) {
    const LIMIT: usize = 28;
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    label.set_max_width_chars(LIMIT as i32);
    // Counting letters is not enough: "home" is wider than four usual ones.
    let fit = |label: &gtk::Label| {
        let wide = |text: &str| label.create_pango_layout(Some(text)).pixel_size().0;
        label.set_width_request(wide(&label.text()).min(wide(&"n".repeat(LIMIT))));
    };
    fit(label);
    label.connect_label_notify(fit);
    // Only now its font is known.
    label.connect_map(fit);
}

fn bind_tab_title(name: &gtk::Label, automatic: &gtk::Label) {
    name.bind_property("visible", automatic, "visible")
        .invert_boolean()
        .sync_create()
        .build();
}

fn seconds_now() -> Option<u64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some(now.as_secs())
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

/// Open an address from the output in the browser. The engine tells web addresses only, and
/// nothing else may leave from here either.
#[cfg(feature = "ghostty-pane")]
fn open_web(target: &str) -> std::result::Result<(), String> {
    let scheme = glib::Uri::parse_scheme(target);
    if !matches!(scheme.as_deref(), Some("http" | "https")) {
        return Err("Could not open the link: it is not a web address.".into());
    }
    gio::AppInfo::launch_default_for_uri(target, gio::AppLaunchContext::NONE)
        .map_err(|error| format!("Could not open the link: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kajo::attention::issue_attention_token;
    use std::time::{Duration, Instant};

    /// GTK command dispatch to verified widget state, not key-to-pixel time.
    fn vte(screen: &gtk::Widget) -> &vte::Terminal {
        screen.downcast_ref().expect("a VTE pane")
    }

    #[test]
    #[ignore = "benchmark: run alone on a private display with --nocapture"]
    fn measure_workbench() {
        use crate::palette::{Entry, Mode, Palette};
        use kajo::plugin::{text_manifest, Context};

        gtk::test_synced(|| {
            let context = glib::MainContext::default();
            let wait = |ready: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(3);
                while !ready() {
                    assert!(Instant::now() < deadline, "workbench did not settle");
                    if !context.iteration(false) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            };
            let status = gtk::Label::new(None);
            let deck = Deck::new(&status, Preferences::default());
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&deck.widget));
            let window = gtk::ApplicationWindow::builder()
                .child(&overlay)
                .default_width(900)
                .default_height(580)
                .build();
            let palette = Palette::install(&overlay, || {});
            let find = crate::terminal_find::FindBar::install(&overlay, &deck.widget);
            window.present();
            let open = |split| Open {
                directory: "/".into(),
                split,
                ..Open::default()
            };
            let start = Instant::now();
            deck.start_in(
                Engine::Vte,
                &window,
                open(None),
                &status,
                vec!["/usr/bin/seq".into(), "1".into(), "1000".into()],
                None,
            )
            .unwrap();
            let left = deck.active().unwrap();
            wait(&|| !vte(&left).is_input_enabled());
            println!("history_pane_to_exit_us,{}", start.elapsed().as_micros());
            let page = left.parent().and_downcast::<gtk::Paned>().unwrap();
            let start = Instant::now();
            deck.start_in(
                Engine::Vte,
                &window,
                open(Some(Split::Beside)),
                &status,
                vec!["/usr/bin/seq".into(), "1".into(), "8000000".into()],
                Some(page),
            )
            .unwrap();
            let right = deck.active().unwrap();
            assert_ne!(left, right);
            wait(&|| vte(&right).cursor_position().1 > 100);
            println!("split_to_100_rows_us,{}", start.elapsed().as_micros());
            let slow = text_manifest(
                "slow",
                "Slow",
                "/bin/sleep".into(),
                vec!["2".into()],
                Context::None,
                false,
            );
            let plugin = std::thread::spawn(move || {
                slow.invoke("run", None, serde_json::Value::Null, false, "timing")
            });
            // This test runs alone. Verify the actual sleep child, not just
            // a worker thread which might not have run yet.
            let sleeper = || {
                let result = std::process::Command::new("pgrep")
                    .args(["-P", &std::process::id().to_string(), "-x", "sleep"])
                    .output()
                    .unwrap();
                String::from_utf8(result.stdout)
                    .unwrap()
                    .trim()
                    .parse::<u32>()
                    .ok()
            };
            wait(&|| sleeper().is_some());
            let pid = sleeper().expect("slow plugin stopped before sampling");
            println!("sample,palette_focus_us,pane_switch_us,history_search_us");
            for i in 0..20 {
                let row = vte(&right).cursor_position().1;
                wait(&|| vte(&right).cursor_position().1 > row);
                let entries = (0..32)
                    .map(|n| Entry::new(&format!("Command {n}"), "", || {}))
                    .collect();
                let start = Instant::now();
                palette.show(Mode::Commands, entries, None);
                assert!(palette_has_focus(window.upcast_ref()));
                let focus = start.elapsed();
                palette.dismiss();
                assert_eq!(deck.active(), Some(right.clone()));
                let start = Instant::now();
                deck.focus_other();
                assert_eq!(GtkWindowExt::focus(&window), Some(left.clone().upcast()));
                let switch = start.elapsed();
                find.open(&left, None);
                let query = (110 + i).to_string();
                let start = Instant::now();
                find.probe_search(&query);
                assert_eq!(
                    screen::selected_text(&left).as_deref(),
                    Some(query.as_str())
                );
                let search = start.elapsed();
                assert!(!plugin.is_finished(), "slow plugin already finished");
                println!(
                    "{i},{},{},{}",
                    focus.as_micros(),
                    switch.as_micros(),
                    search.as_micros()
                );
                deck.focus_other();
                find.pane_focused(&right);
            }
            assert_eq!(sleeper(), Some(pid), "slow plugin exited during sampling");
            window.close();
            plugin.join().unwrap().unwrap();
        });
    }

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
            let at_root = || Open {
                directory: "/".into(),
                ..Open::default()
            };
            deck.start(&window, at_root(), &status, shell.clone(), None)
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
            deck.start(&window, at_root(), &status, shell, None)
                .unwrap();
            assert!(in_palette(), "background work took the keyboard");
            // Showing its tab focuses the shell too, but only once the tab is drawn.
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !deck.active().is_some_and(|pane| pane.is_mapped()) || context.pending() {
                assert!(Instant::now() < deadline, "the tab does not show");
                context.iteration(false);
            }
            assert!(in_palette(), "a tab that came into view took the keyboard");

            // The first shell's tab is hidden now, so closing the palette
            // falls back to the active shell instead of staying in it.
            palette.dismiss();
            let focus = gtk::prelude::GtkWindowExt::focus(&window);
            assert!(focus.is_some());
            assert_eq!(focus, deck.active().map(|pane| screen::focus_target(&pane)));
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
            let open = Open {
                directory: "/".into(),
                worktree: Some("/".into()),
                ..Open::default()
            };
            deck.start(
                &window,
                open,
                &gtk::Label::new(None),
                // A failed start, so the pane stays.
                vec!["/bin/sh".into(), "-c".into(), "exit 1".into()],
                None,
            )
            .unwrap();
            let terminal = deck.panes.borrow()[0].terminal.upgrade().unwrap();
            assert!(deck.live_workspace_panes("/").is_empty());
            let token = deck.model.borrow().panes()[0].attention_token.clone();
            let submit = |reason: &str| {
                let signal =
                    AttentionSignal::read(AttentionSignal::request(&token, reason).unwrap())
                        .unwrap();
                deck.note_attention(signal, issue_attention_token().unwrap())
                    .unwrap()
            };
            let (workspace, first) = submit("First request");
            let (_, second) = submit("Second request");
            let mark = deck.panes.borrow()[0].mark.upgrade().unwrap();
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
            while !deck.model.borrow().panes()[0].finished {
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

    #[test]
    fn the_status_line_says_who_has_control_only_while_that_tab_is_open() {
        gtk::test_synced(|| {
            let (line, mut notices) = (gtk::Label::new(None), Notices::default());
            let mut ids = model::Deck::default();
            let (shell, lasting) = {
                let mut open = || {
                    let directory = "/".into();
                    ids.open(Open {
                        directory,
                        ..Open::default()
                    })
                    .unwrap()
                };
                (open(), open())
            };
            notices.set(lasting, &line, "Another device has control.", true);
            assert_eq!(line.text(), "Another device has control.");
            notices.show(shell);
            assert_eq!(line.text(), "");
            // It changed in the background.
            notices.set(lasting, &line, "Could not take over.", false);
            assert_eq!(line.text(), "");
            notices.show(lasting);
            assert_eq!(line.text(), "Could not take over.");
            notices.set(lasting, &line, "", true);
            assert_eq!(line.text(), "");
            // What others say stays, whichever tab is open.
            notices.set(lasting, &line, "Another device has control.", true);
            line.set_text("Workspace saved.");
            notices.show(shell);
            assert_eq!(line.text(), "Workspace saved.");
            // And comes back when a notice was over it.
            notices.show(lasting);
            assert_eq!(line.text(), "Another device has control.");
            notices.show(shell);
            assert_eq!(line.text(), "Workspace saved.");
            notices.show(lasting);
            notices.set(lasting, &line, "", true);
            assert_eq!(line.text(), "Workspace saved.");
            // A closed tab takes its own notice along, and not the same one of another.
            for id in [shell, lasting] {
                notices.set(id, &line, "Another device has control.", id == lasting);
            }
            notices.forget(shell);
            assert_eq!(line.text(), "Another device has control.");
            notices.forget(lasting);
            assert_eq!(line.text(), "Workspace saved.");
            assert!(notices.of.is_empty());
        });
    }

    #[test]
    fn every_new_pane_has_the_builds_engine_and_an_agent_its_launch() {
        gtk::test_synced(|| {
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            let window = gtk::ApplicationWindow::builder()
                .child(&deck.widget)
                .build();
            window.present();
            let status = gtk::Label::new(None);
            deck.open_initial(&window, &status).unwrap();
            deck.split(&window, &status, false).unwrap();
            let tab = |split: Option<&str>| Tab {
                title: None,
                directory: "/".into(),
                split_directory: split.map(Into::into),
                stacked: false,
            };
            let entry = Entry {
                root: "/".into(),
                name: None,
                tabs: vec![tab(Some("/")), tab(None)],
            };
            let layout = WorkspaceLayout::prepare(entry).unwrap();
            deck.restore_workspace(&window, layout, &status).unwrap();
            let before = seconds_now().unwrap();
            let agent = Open {
                directory: "/".into(),
                worktree: Some("/".into()),
                agent: Some("Agent".into()),
                ..Open::default()
            };
            let argv = vec!["/bin/sh".into(), "-c".into(), "sleep 20".into()];
            deck.start(&window, agent, &status, argv, None).unwrap();

            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while deck
                .panes
                .borrow()
                .iter()
                .any(|p| p.child_pid.get().is_none())
            {
                assert!(Instant::now() < deadline, "A pane has no process");
                context.iteration(false);
                std::thread::sleep(Duration::from_millis(1));
            }
            let panes = deck.panes.borrow();
            assert_eq!(panes.len(), 6);
            for pane in panes.iter() {
                let is_vte = pane.terminal.upgrade().unwrap().is::<vte::Terminal>();
                assert_eq!(is_vte, !cfg!(feature = "ghostty-pane"));
            }
            let (agent, shells) = panes.split_last().unwrap();
            let (pid, launched_at) = agent.launcher.get().expect("the agent's launch");
            assert_eq!(Some(pid), agent.child_pid.get());
            assert!((before..=seconds_now().unwrap()).contains(&launched_at));
            assert!(shells.iter().all(|shell| shell.launcher.get().is_none()));
            drop(panes);
            window.close();
        });
    }

    #[test]
    #[allow(deprecated)]
    fn a_tab_is_named_by_a_double_click_or_a_right_click_on_it() {
        gtk::test_synced(|| {
            let heading = gtk::Label::new(None);
            let deck = Deck::new(&heading, Preferences::default());
            let all = gtk::Box::new(gtk::Orientation::Vertical, 0);
            all.append(&heading);
            all.append(&deck.widget);
            let window = gtk::ApplicationWindow::builder()
                .child(&all)
                .default_width(700)
                .default_height(300)
                .build();
            window.present();
            let context = glib::MainContext::default();
            let wait = |what: &str, done: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !done() {
                    assert!(Instant::now() < deadline, "Timed out: {what}");
                    context.iteration(false);
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            let status = gtk::Label::new(None);
            deck.open_initial(&window, &status).unwrap();
            let click = |on: &gtk::Widget, button: u32, signal: &str, presses: i32| {
                let gestures = on.observe_controllers();
                let gesture = (0..gestures.n_items())
                    .filter_map(|i| gestures.item(i).and_downcast::<gtk::GestureClick>())
                    .find(|gesture| gesture.button() == button)
                    .expect("no such click");
                gesture.emit_by_name::<()>(signal, &[&presses, &1f64, &1f64]);
            };
            let dialog = || {
                gtk::Window::list_toplevels()
                    .into_iter()
                    .filter_map(|top| top.downcast::<gtk::Dialog>().ok())
                    .find(|dialog| dialog.is_visible())
            };
            let answer = |name: &str| {
                wait("the question for a name", &|| dialog().is_some());
                let dialog = dialog().unwrap();
                let field = dialog.content_area().first_child();
                field.and_downcast::<gtk::Entry>().unwrap().set_text(name);
                dialog.response(gtk::ResponseType::Accept);
                wait("the end of the question", &|| !dialog.is_visible());
            };
            let choose = |on: &gtk::Widget| {
                click(on, 3, "pressed", 1);
                let menu = on.last_child().and_downcast::<gtk::PopoverMenu>().unwrap();
                menu.activate_action("tab.rename", None).unwrap();
                menu.popdown();
            };
            let titles = || -> Vec<String> {
                let view = deck.model.borrow().view();
                view.tabs.into_iter().map(|tab| tab.title).collect()
            };

            // One tab has no strip. Its name is in the title bar.
            choose(heading.upcast_ref());
            answer("Only");
            assert_eq!(titles(), ["Only"]);

            deck.open_here(&window, &status).unwrap();
            let tab = |at: u32| {
                let page = deck.widget.nth_page(Some(at)).unwrap();
                deck.widget.tab_label(&page).unwrap()
            };
            // One click only goes there, and two name that tab, also if another is shown.
            click(&tab(0), 1, "released", 1);
            let until = Instant::now() + Duration::from_millis(100);
            wait("a moment", &|| Instant::now() > until);
            assert!(dialog().is_none());
            click(&tab(0), 1, "released", 2);
            answer("First");
            choose(&tab(1));
            answer("Second");
            assert_eq!(titles(), ["First", "Second"]);
            // A short name with wide letters is there in full.
            click(&tab(0), 1, "released", 2);
            answer("mmmm");
            let name = tab(0).first_child().and_downcast::<gtk::Label>().unwrap();
            wait("the whole name", &|| {
                name.text() == "mmmm" && name.width() > 0 && !name.layout().is_ellipsized()
            });
            // A blank name gives the shell's title back.
            click(&tab(0), 1, "released", 2);
            answer("");
            assert_ne!(titles()[0], "First");
            window.close();
        });
    }

    #[test]
    fn a_bell_marks_a_tab_out_of_sight_until_it_is_shown() {
        gtk::test_synced(|| {
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            let window = gtk::ApplicationWindow::builder()
                .child(&deck.widget)
                .build();
            window.present();
            let fixture = std::env::temp_dir().join(format!("kajo-bell-{}", std::process::id()));
            std::fs::create_dir(&fixture).unwrap();
            let context = glib::MainContext::default();
            let wait = |what: &str, done: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !done() {
                    assert!(Instant::now() < deadline, "Timed out: {what}");
                    while context.pending() {
                        context.iteration(false);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            // Each shell sets a title, which ends in a BEL that must not ring.
            // It rings once a file named after it appears.
            let start = |engine: Engine, name: &str| {
                let script = format!(
                    "printf '\\033]0;ready {name}\\007'; until [ -e {name} ]; do sleep .02; done; \
                     printf '\\a\\033]0;rang {name}\\007'; sleep 20"
                );
                let open = Open {
                    directory: fixture.to_str().unwrap().into(),
                    ..Open::default()
                };
                let argv = vec!["/bin/sh".into(), "-c".into(), script];
                deck.start_in(engine, &window, open, &gtk::Label::new(None), argv, None)
                    .unwrap();
                deck.model.borrow().active_id().unwrap()
            };
            let titled = |id: PaneId, title: &str| {
                let model = deck.model.borrow();
                model.pane(id).unwrap().status_title().contains(title)
            };
            let mark = |id: PaneId| {
                let panes = deck.panes.borrow();
                let mark = panes.iter().find(|pane| pane.id == id).unwrap();
                let mark = mark.mark.upgrade().unwrap();
                (mark.property::<bool>("visible"), mark.tooltip_text())
            };
            let rung = (true, Some(kajo::deck::BELL.into()));

            let tabs = [
                ("vte", start(Engine::Vte, "vte")),
                #[cfg(feature = "ghostty-pane")]
                ("ghostty", start(Engine::Ghostty, "ghostty")),
            ];
            let here = start(Engine::Vte, "here");
            for (name, id) in &tabs {
                wait("the title", &|| titled(*id, &format!("ready {name}")));
                assert_eq!(mark(*id), (false, None), "a title rang in {name}");
                std::fs::write(fixture.join(name), "").unwrap();
                wait("the bell", &|| mark(*id) == rung);
                assert_eq!(deck.model.borrow().active_id(), Some(here));
            }
            // The tab in sight stays unmarked.
            std::fs::write(fixture.join("here"), "").unwrap();
            wait("the end of the ring", &|| titled(here, "rang here"));
            assert_eq!(mark(here), (false, None));

            // Bringing the strip up to date sets no tooltip that stays the same.
            let row = {
                let panes = deck.panes.borrow();
                let pane = panes.iter().find(|pane| pane.id == here).unwrap();
                pane.title.upgrade().unwrap().parent().unwrap()
            };
            let tip = row.tooltip_text().unwrap();
            assert!(tip.contains("rang here"), "{tip}");
            let set = Rc::new(Cell::new(0));
            row.connect_tooltip_text_notify({
                let set = set.clone();
                move |_| set.set(set.get() + 1)
            });
            deck.render();
            assert_eq!(set.get(), 0, "the same tooltip was set again");

            // Going there answers it, by Next Attention or by choosing the tab.
            assert_eq!(deck.next_attention().as_deref(), Some(kajo::deck::BELL));
            wait("the first mark to clear", &|| !mark(tabs[0].1).0);
            if let Some((_, id)) = tabs.get(1) {
                deck.widget.set_current_page(Some(1));
                wait("the second mark to clear", &|| !mark(*id).0);
            }
            window.close();
            std::fs::remove_dir_all(&fixture).unwrap();
        });
    }

    #[test]
    fn a_shell_that_ends_takes_its_pane_along_and_the_keyboard_only_from_itself() {
        gtk::test_synced(|| {
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            // As in the window: the terminals lie in an overlay, a field beside them.
            let (sides, panes) = (gtk::Box::default(), gtk::Overlay::new());
            let field = gtk::Entry::new();
            panes.set_child(Some(&deck.widget));
            crate::ui::offer_new_shell(&panes, &deck.widget);
            let find = crate::terminal_find::FindBar::install(&panes, &deck.widget);
            sides.append(&panes);
            sides.append(&field);
            let window = gtk::ApplicationWindow::builder().child(&sides).build();
            window.add_action(&gio::SimpleAction::new("builtin.new-shell", None));
            window.present();
            let fixture = std::env::temp_dir().join(format!("kajo-exit-{}", std::process::id()));
            std::fs::create_dir(&fixture).unwrap();
            let context = glib::MainContext::default();
            let wait = |what: &str, done: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !done() {
                    assert!(Instant::now() < deadline, "Timed out: {what}");
                    while context.pending() {
                        context.iteration(false);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            // Whatever is still to happen, such as an offer of the keyboard, has happened.
            let settle = || {
                let until = Instant::now() + Duration::from_millis(150);
                wait("a moment", &|| Instant::now() > until);
            };
            // Each shell runs until a file named after it appears, and then `last`.
            let start = |engine: Engine, name: &str, last: &str, page: Option<gtk::Paned>| {
                let open = Open {
                    directory: fixture.to_str().unwrap().into(),
                    split: page.is_some().then_some(Split::Beside),
                    ..Open::default()
                };
                let script = format!("until [ -e {name} ]; do sleep .02; done; {last}");
                let argv = vec!["/bin/sh".into(), "-c".into(), script];
                deck.start_in(engine, &window, open, &gtk::Label::new(None), argv, page)
                    .unwrap();
                deck.model.borrow().active_id().unwrap()
            };
            let end = |name: &str| std::fs::write(fixture.join(name), "").unwrap();
            let gone = |id: PaneId| {
                deck.model.borrow().pane(id).is_none() && deck.terminal_of(id).is_none()
            };
            let keys = || gtk::prelude::GtkWindowExt::focus(&window);
            let typing_in =
                |id: PaneId| keys() == Some(screen::focus_target(&deck.terminal_of(id).unwrap()));

            let engines = [
                ("vte", (|| Engine::Vte) as fn() -> Engine),
                #[cfg(feature = "ghostty-pane")]
                ("ghostty", || Engine::Ghostty),
            ];
            for (engine, kind) in engines {
                let start = |name: &str, last: &str, page| {
                    start(kind(), &format!("{engine}-{name}"), last, page)
                };
                let end = |name: &str| end(&format!("{engine}-{name}"));
                let hidden = start("hidden", "exit 0", None);
                let stays = start("stays", "exit 0", None);
                let front = start("front", "exit 0", None);
                wait("the keyboard", &|| typing_in(front));

                // The tab in front goes, and the one beside it takes over.
                end("front");
                wait("the tab in front to close", &|| gone(front));
                wait("the next one to take the keyboard", &|| typing_in(stays));
                assert_eq!(deck.widget.n_pages(), 2, "{engine}");

                // One out of sight goes without a trace.
                end("hidden");
                wait("the tab out of sight to close", &|| gone(hidden));
                settle();
                assert!(typing_in(stays) && deck.widget.n_pages() == 1, "{engine}");

                // Half of a split leaves the other half its tab.
                let split = start("split", "exit 0", deck.page_of(stays));
                wait("the split to have the keyboard", &|| typing_in(split));
                end("split");
                wait("the split to close", &|| gone(split));
                wait("the other half to take the keyboard", &|| typing_in(stays));
                assert_eq!(deck.widget.n_pages(), 1, "{engine}");

                // The other half moves over when the first goes, and keeps the keyboard.
                let first = start("first", "exit 0", None);
                let second = start("second", "exit 0", deck.page_of(first));
                settle();
                assert!(typing_in(second), "{engine}");
                end("first");
                wait("the first half to close", &|| gone(first));
                settle();
                assert!(typing_in(second), "{engine}");
                end("second");
                wait("the second half to close", &|| gone(second));
                wait("the next one to take the keyboard", &|| typing_in(stays));

                // Find goes on in the one half when the other goes.
                let other = start("other", "exit 0", deck.page_of(stays));
                settle();
                let searched = deck.terminal_of(stays).unwrap();
                assert!(deck.activate(&searched));
                settle();
                find.open(&searched, deck.searcher(&searched));
                let typing = keys();
                assert!(find.is_open() && !typing_in(stays), "{engine}");
                end("other");
                wait("the other half to close", &|| gone(other));
                settle();
                assert!(find.is_open() && keys() == typing, "{engine}");
                deck.focus();

                // It closes with the pane it searches, and the next one takes the keyboard.
                let own = start("own", "exit 0", None);
                settle();
                let searched = deck.terminal_of(own).unwrap();
                find.open(&searched, deck.searcher(&searched));
                assert!(find.is_open() && !typing_in(own), "{engine}");
                end("own");
                wait("the searched tab to close", &|| gone(own));
                wait("the next one to take the keyboard", &|| typing_in(stays));
                assert!(!find.is_open(), "{engine}");

                // It also closes when the keyboard was elsewhere by then, and stays there.
                let own = start("half", "exit 0", deck.page_of(stays));
                settle();
                let searched = deck.terminal_of(own).unwrap();
                find.open(&searched, deck.searcher(&searched));
                assert!(field.grab_focus());
                let typing = keys();
                end("half");
                wait("the searched half to close", &|| gone(own));
                settle();
                assert!(!find.is_open() && keys() == typing, "{engine}");
                deck.focus();

                // What a signal ended stays to be read.
                let killed = start("killed", "kill -9 $$", None);
                end("killed");
                wait("the end by a signal", &|| {
                    deck.model.borrow().pane(killed).unwrap().finished
                });
                settle();
                let title = deck.model.borrow().pane(killed).unwrap().status_title();
                assert!(title.ends_with("(ended)") && !gone(killed), "{title}");
                deck.close_pane(killed);

                // Who types beside the terminals goes on typing there.
                let front = start("aside", "exit 0", None);
                settle();
                assert!(field.grab_focus());
                let typing = keys();
                assert!(typing.as_ref().is_some_and(|keys| keys.is_ancestor(&field)));
                end("aside");
                wait("the tab in front to close", &|| gone(front));
                settle();
                assert_eq!(keys(), typing, "{engine} took the keyboard");
                assert_eq!(deck.active_id(), Some(stays));
                // Going there takes it as before.
                deck.focus();
                assert!(typing_in(stays), "{engine}");

                // The last one leaves the window empty, ready for a new one.
                let searched = deck.terminal_of(stays).unwrap();
                find.open(&searched, deck.searcher(&searched));
                end("stays");
                wait("the last tab to close", &|| gone(stays));
                assert_eq!(deck.widget.n_pages(), 0, "{engine}");
                assert!(deck.active_id().is_none() && !deck.has_live_sessions());
                settle();
                assert!(!find.is_open(), "{engine}");
                let button = keys().and_downcast::<gtk::Button>().unwrap();
                assert_eq!(button.label().as_deref(), Some("New Shell"), "{engine}");
                let again = start("again", "exit 0", None);
                wait("the keyboard again", &|| typing_in(again));
                assert!(!button.is_visible(), "{engine}");

                // Nor does the button take it from who types elsewhere.
                settle();
                assert!(field.grab_focus());
                let typing = keys();
                end("again");
                wait("the last tab to close again", &|| gone(again));
                settle();
                assert!(button.is_visible() && keys() == typing, "{engine}");
            }
            window.close();
            std::fs::remove_dir_all(&fixture).unwrap();
        });
    }

    #[test]
    fn moved_dragged_and_promoted_tabs_keep_the_model_and_notebook_in_one_order() {
        gtk::test_synced(|| {
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            let window = gtk::ApplicationWindow::builder()
                .child(&deck.widget)
                .build();
            window.present();
            let status = gtk::Label::new(None);
            let shell = || vec!["/bin/sh".into(), "-c".into(), "sleep 5".into()];
            let at_root = || Open {
                directory: "/".into(),
                ..Open::default()
            };
            for _ in 0..3 {
                deck.start(&window, at_root(), &status, shell(), None)
                    .unwrap();
            }
            let ids: Vec<PaneId> = deck.panes.borrow().iter().map(|pane| pane.id).collect();
            let (a, b, c) = (ids[0], ids[1], ids[2]);
            let model_order = || -> Vec<PaneId> {
                deck.model
                    .borrow()
                    .tabs()
                    .iter()
                    .map(|tab| tab.owner)
                    .collect()
            };
            let notebook_order = || -> Vec<PaneId> {
                (0..deck.widget.n_pages())
                    .filter_map(|index| deck.widget.nth_page(Some(index)))
                    .filter_map(|page| deck.page_owner(&page))
                    .collect()
            };
            assert_eq!(model_order(), [a, b, c]);
            assert_eq!(notebook_order(), model_order());

            // Move Tab Left from the active, last tab.
            deck.move_tab(-1);
            assert_eq!(model_order(), [a, c, b]);
            assert_eq!(notebook_order(), model_order());

            // Drag the first tab to the end, as the tab strip does.
            let first = deck.page_of(a).unwrap();
            deck.widget.reorder_child(&first, Some(2));
            assert_eq!(model_order(), [c, b, a]);
            assert_eq!(notebook_order(), model_order());

            // Split the middle tab, then close its owner: the split takes
            // the owner's place in both.
            let middle = deck.terminal_of(b).unwrap();
            assert!(deck.activate(&middle));
            let page = deck.page_of(b).unwrap();
            let split = Open {
                split: Some(Split::Beside),
                ..at_root()
            };
            deck.start(&window, split, &status, shell(), Some(page.clone()))
                .unwrap();
            let d = deck.panes.borrow().last().unwrap().id;
            let survivor = deck.terminal_of(d).unwrap();
            // Clicking the other pane's × takes focus before confirmation.
            let close = deck.close_button(b).unwrap();
            assert!(close.grab_focus());
            close.set_sensitive(false);
            deck.close_pane(b);
            assert_eq!(model_order(), [c, d, a]);
            assert_eq!(notebook_order(), model_order());
            assert_eq!(
                page.start_child(),
                deck.terminal_of(d),
                "the split moved to the owner's side of the page"
            );
            assert!(page.end_child().is_none());
            assert_eq!(
                gtk::prelude::GtkWindowExt::focus(&window).as_ref(),
                Some(&screen::focus_target(&survivor)),
                "closing the other pane must leave the shell ready to type"
            );
            window.close();
        });
    }
}
