use gtk::{gdk, gio, glib, prelude::*};
use kajo::attention::{issue_attention_token, AttentionSignal, ATTENTION_TOKEN_ENV};
use kajo::workbench::WorkSession;
use kajo::{AgentContext, AgentTool, Error, Result};
use std::{
    cell::{Cell, RefCell},
    env,
    path::Path,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};
use vte::prelude::*;

const MAX_PANES: u32 = 12;
const SCROLLBACK_LINES: i64 = 10_000;
const FONT_SIZE: f64 = 12.0;

fn program_title(title: &str) -> String {
    title.chars().take(256).filter(|ch| {
        !ch.is_control()
            && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }).collect::<String>().trim().chars().take(80).collect()
}

fn style_terminal(terminal: &vte::Terminal) {
    fn color(rgb: u32) -> gdk::RGBA {
        let channel = |shift: u32| ((rgb >> shift) & 255u32) as f32 / 255.0;
        gdk::RGBA::new(channel(16), channel(8), channel(0), 1.0)
    }
    // Ghostty's stock named ANSI colors; VTE supplies the rest of the cube.
    let ansi = [
        0x1D1F21, 0xCC6666, 0xB5BD68, 0xF0C674, 0x81A2BE, 0xB294BB, 0x8ABEB7, 0xC5C8C6, 0x666666,
        0xD54E53, 0xB9CA4A, 0xE7C547, 0x7AA6DA, 0xC397D8, 0x70C0B1, 0xEAEAEA,
    ]
    .map(color);
    let background = color(0x282C34);
    let foreground = color(0xFFFFFF);
    terminal.set_colors(Some(&foreground), Some(&background), &ansi.each_ref());
    terminal.set_color_cursor(Some(&foreground));
    terminal.set_color_cursor_foreground(Some(&background));
    terminal.set_color_highlight(Some(&color(0x4A5D78)));
    terminal.set_color_highlight_foreground(Some(&foreground));
    terminal.set_font(Some(&gtk::pango::FontDescription::from_string(&format!(
        "JetBrains Mono, monospace {FONT_SIZE}"
    ))));
    terminal.set_cursor_shape(vte::CursorShape::Block);
    terminal.add_css_class("kajo-screen");
}

#[derive(Clone)]
pub struct Deck {
    pub widget: gtk::Notebook,
    heading: gtk::Label,
    worktrees: Rc<RefCell<Vec<(vte::Terminal, String)>>>,
    attention: Rc<RefCell<AttentionTabs>>,
}

#[derive(Default)]
struct AttentionTabs {
    sequence: u64,
    tabs: Vec<AttentionTab>,
}

struct AttentionTab {
    widget: glib::WeakRef<vte::Terminal>,
    mark: glib::WeakRef<gtk::Label>,
    token: String,
    launcher: Rc<Cell<Option<(i32, u64)>>>,
    pending: Option<(u64, String)>,
}

pub struct SelectedCommit {
    pub terminal: vte::Terminal,
    pub worktree: String,
    pub hash: String,
}

impl Deck {
    pub fn new(heading: &gtk::Label) -> Self {
        let widget = gtk::Notebook::new();
        widget.set_vexpand(true);
        widget.set_scrollable(true);
        widget.set_show_border(false);
        widget.set_show_tabs(false);
        widget.add_css_class("kajo-tabs");
        let header = heading.downgrade();
        widget.connect_switch_page(move |notebook, page, _| {
            if let Some(header) = header.upgrade() {
                let title = notebook
                    .tab_label(page)
                    .and_then(|tab| tab.first_child())
                    .and_downcast::<gtk::Label>()
                    .map(|label| label.text())
                    .unwrap_or_default();
                header.set_text(&title);
            }
            let page = page.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(page) = page.upgrade().filter(|page| page.is_mapped()) {
                    page.grab_focus();
                }
            });
        });
        Self {
            widget,
            heading: heading.clone(),
            worktrees: Rc::default(),
            attention: Rc::default(),
        }
    }

    pub fn open(
        &self,
        window: &gtk::ApplicationWindow,
        path: Option<&str>,
        status: &gtk::Label,
    ) -> Result<()> {
        self.start(
            window,
            path,
            status,
            vec![login_shell()?, "-i".into()],
            None,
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
            Some(&context.worktree),
            status,
            tool.launch_args(context, task)?,
            Some(tool.label()),
        )
    }

    fn start(
        &self,
        window: &gtk::ApplicationWindow,
        path: Option<&str>,
        status: &gtk::Label,
        argv: Vec<String>,
        title_prefix: Option<&str>,
    ) -> Result<()> {
        if self.widget.n_pages() >= MAX_PANES {
            return Err(Error::new("Close a terminal before opening another."));
        }
        let cwd = path
            .map(str::to_owned)
            .or_else(|| env::var("HOME").ok())
            .filter(|cwd| Path::new(cwd).is_absolute() && !cwd.contains('\0'))
            .ok_or_else(|| Error::new("The shell needs an absolute starting directory."))?;
        let title = Path::new(&cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&cwd);
        let title = match title_prefix {
            Some(prefix) => format!("{prefix} · {title}"),
            None if path.is_some() => title.to_owned(),
            None => "Shell".into(),
        };
        let terminal = vte::Terminal::new();
        style_terminal(&terminal);
        terminal.set_scrollback_lines(SCROLLBACK_LINES as _);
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
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(30);
        let mark = gtk::Label::new(Some("●"));
        mark.set_visible(false);
        let token = title_prefix.map(|_| issue_attention_token()).transpose()?;
        let launcher = Rc::new(Cell::new(None));
        if let Some(token) = &token {
            self.attention.borrow_mut().tabs.push(AttentionTab {
                widget: terminal.downgrade(),
                mark: mark.downgrade(),
                token: token.clone(),
                launcher: launcher.clone(),
                pending: None,
            });
        }
        let tab = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        tab.set_tooltip_text(Some(&cwd));
        tab.append(&label);
        tab.append(&mark);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some("Close terminal"));
        close.add_css_class("flat");
        tab.append(&close);
        if let Some(worktree) = path {
            self.worktrees
                .borrow_mut()
                .push((terminal.clone(), worktree.into()));
        }
        let page = self.widget.append_page(&terminal, Some(&tab));
        self.widget.set_show_tabs(self.widget.n_pages() > 1);
        self.heading.set_visible(self.widget.n_pages() < 2);
        self.widget.set_current_page(Some(page));
        self.heading.set_text(&title);
        gtk::prelude::GtkWindowExt::set_focus(window, Some(&terminal));
        terminal.grab_focus();
        let in_progress = Rc::new(std::cell::Cell::new(true));
        label.connect_label_notify({
            let (notebook, terminal, heading) = (
                self.widget.downgrade(),
                terminal.downgrade(),
                self.heading.downgrade(),
            );
            move |label| {
                if let (Some(notebook), Some(terminal), Some(heading)) =
                    (notebook.upgrade(), terminal.upgrade(), heading.upgrade())
                {
                    if notebook.page_num(&terminal) == notebook.current_page() {
                        heading.set_text(&label.text());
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
            let label = label.downgrade();
            move |terminal, _| {
                in_progress.set(false);
                launcher.set(None);
                terminal.set_input_enabled(false);
                if let Some(label) = label.upgrade() {
                    label.set_text(&format!("{} (ended)", label.text()));
                }
            }
        });

        close.connect_clicked({
            let notebook = self.widget.downgrade();
            let worktrees = self.worktrees.clone();
            let attention = self.attention.clone();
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
                let worktrees = worktrees.clone();
                let attention = attention.clone();
                let heading = heading.clone();
                let button = button.clone();
                button.set_sensitive(false);
                glib::spawn_future_local(async move {
                    let confirmed = if live {
                        let dialog = gtk::MessageDialog::builder()
                            .transient_for(&window)
                            .modal(true)
                            .text("Close this terminal and its local session?")
                            .buttons(gtk::ButtonsType::OkCancel)
                            .build();
                        let confirmed = dialog.run_future().await == gtk::ResponseType::Ok;
                        dialog.close();
                        confirmed
                    } else {
                        true
                    };
                    if confirmed {
                        worktrees
                            .borrow_mut()
                            .retain(|(widget, _)| widget != &terminal);
                        attention.borrow_mut().tabs.retain(|tab| {
                            tab.widget
                                .upgrade()
                                .is_some_and(|widget| widget != terminal)
                        });
                        if let Some(page) = notebook.page_num(&terminal) {
                            notebook.remove_page(Some(page));
                            notebook.set_show_tabs(notebook.n_pages() > 1);
                            if let Some(heading) = heading.upgrade() {
                                heading.set_visible(notebook.n_pages() < 2);
                                if notebook.n_pages() == 0 {
                                    heading.set_text("");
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
        let token_assignment = format!(
            "{ATTENTION_TOKEN_ENV}={}",
            token.as_deref().unwrap_or_default()
        );
        let launched_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|now| now.as_secs());
        terminal.spawn_async(
            vte::PtyFlags::DEFAULT,
            Some(&cwd),
            &argv.iter().map(String::as_str).collect::<Vec<_>>(),
            &[&token_assignment],
            glib::SpawnFlags::SEARCH_PATH,
            || {},
            5_000,
            None::<&gio::Cancellable>,
            move |result| {
                if let Ok(pid) = result.as_ref() {
                    if token.is_some() && in_progress.get() {
                        launcher.set(launched_at.map(|time| (pid.0, time)));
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
        self.widget
            .nth_page(self.widget.current_page())
            .and_downcast()
    }

    pub fn is_active(&self, terminal: &vte::Terminal) -> bool {
        self.active().as_ref() == Some(terminal)
    }

    pub fn focus(&self) {
        if let Some(terminal) = self.active() {
            terminal.grab_focus();
        }
    }

    pub fn has_live_sessions(&self) -> bool {
        (0..self.widget.n_pages()).any(|page| {
            self.widget
                .nth_page(Some(page))
                .and_downcast::<vte::Terminal>()
                .is_some_and(|terminal| terminal.is_input_enabled())
        })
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
        }
    }

    pub fn zoom(&self, step: Option<i32>) {
        if let Some(terminal) = self.active() {
            let scale = step.map_or(1.0, |step| {
                (((terminal.font_scale() * FONT_SIZE).round() + f64::from(step)).clamp(8.0, 32.0))
                    / FONT_SIZE
            });
            terminal.set_font_scale(scale);
        }
    }

    pub fn note_attention(&self, signal: AttentionSignal) -> Result<()> {
        let mut attention = self.attention.borrow_mut();
        attention.sequence = attention.sequence.wrapping_add(1);
        let sequence = attention.sequence;
        let tab = attention
            .tabs
            .iter_mut()
            .find(|tab| signal.matches(&tab.token))
            .ok_or_else(|| Error::new("No open Kajo agent tab matches this attention token."))?;
        let mark = tab
            .mark
            .upgrade()
            .ok_or_else(|| Error::new("That agent tab has closed."))?;
        let seen = tab
            .pending
            .as_ref()
            .map(|(order, _)| *order)
            .unwrap_or(sequence);
        tab.pending = Some((seen, signal.reason));
        mark.set_visible(true);
        Ok(())
    }

    pub fn next_attention(&self) -> Option<String> {
        let (terminal, reason) = {
            let mut attention = self.attention.borrow_mut();
            let tab = attention
                .tabs
                .iter_mut()
                .filter(|tab| tab.pending.is_some() && tab.widget.upgrade().is_some())
                .min_by_key(|tab| tab.pending.as_ref().map(|(order, _)| *order))?;
            let (_, reason) = tab.pending.take()?;
            if let Some(mark) = tab.mark.upgrade() {
                mark.set_visible(false);
            }
            (tab.widget.upgrade()?, reason)
        };
        self.widget
            .set_current_page(Some(self.widget.page_num(&terminal)?));
        terminal.grab_focus();
        Some(reason)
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
                && self.widget.page_num(&terminal).is_some())
            .then_some(terminal)
        })
    }

    pub fn jump_to_session(&self, row: &WorkSession) -> bool {
        let Some(page) = self
            .session_tab(row)
            .and_then(|terminal| self.widget.page_num(&terminal))
        else {
            return false;
        };
        self.widget.set_current_page(Some(page));
        self.focus();
        true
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
