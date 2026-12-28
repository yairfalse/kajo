//! Starting agents through Toimija and showing who is working where.

use crate::terminal::Deck;
use gtk::{gio, glib, prelude::*};
use kajo::workbench::WorkSessions;
use kajo::{agent_context, AgentContext, AgentTool, Error, Result};
use std::path::{Path, PathBuf};

use crate::ui::safe;

pub(crate) async fn git_context(path: String) -> Result<AgentContext> {
    gio::spawn_blocking(move || agent_context(Path::new(&path)))
        .await
        .map_err(|_| Error::new("Could not verify the worktree."))?
}

#[allow(deprecated)]
pub(crate) async fn launch_agent(
    window: &gtk::ApplicationWindow,
    deck: &Deck,
    worktree: String,
    status: &gtk::Label,
) -> Result<()> {
    let context = git_context(worktree).await?;
    let dialog = gtk::Dialog::builder()
        .transient_for(window)
        .modal(true)
        .title("Start an agent")
        .default_width(540)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Start", gtk::ResponseType::Accept);
    let form = dialog.content_area();
    form.set_spacing(8);
    form.set_margin_top(12);
    form.set_margin_start(12);
    form.set_margin_end(12);
    form.set_margin_bottom(12);
    let preview = gtk::Label::new(Some(&safe(&format!(
        "Worktree: {}\nBranch: {}",
        context.worktree, context.branch
    ))));
    preview.set_xalign(0.0);
    preview.set_wrap(true);
    preview.set_selectable(true);
    form.append(&preview);
    let tools = gtk::ComboBoxText::new();
    tools.append_text("Codex");
    tools.append_text("Claude Code");
    tools.set_active(Some(0));
    form.append(&tools);
    let note = gtk::Label::new(Some("Enter the task. Toimija will add its current repository session packet when it launches the agent."));
    note.set_xalign(0.0);
    note.set_wrap(true);
    form.append(&note);
    let task = gtk::TextView::new();
    task.set_wrap_mode(gtk::WrapMode::WordChar);
    let scroll = gtk::ScrolledWindow::builder()
        .min_content_height(100)
        .child(&task)
        .build();
    form.append(&scroll);
    let validation = gtk::Label::new(None);
    validation.set_xalign(0.0);
    validation.set_wrap(true);
    form.append(&validation);
    task.grab_focus();
    let launch = loop {
        if dialog.run_future().await != gtk::ResponseType::Accept {
            break None;
        }
        let tool = if tools.active() == Some(1) {
            AgentTool::Claude
        } else {
            AgentTool::Codex
        };
        let text = task.buffer();
        let text = text
            .text(&text.start_iter(), &text.end_iter(), true)
            .to_string();
        match tool.launch_args(&context, &text) {
            Ok(_) => break Some((tool, text)),
            Err(error) => validation.set_text(&safe(&error.to_string())),
        }
    };
    dialog.close();
    if let Some((tool, task)) = launch {
        if git_context(context.worktree.clone()).await? != context {
            return Err(Error::new(
                "The worktree or branch changed. Review the launch again.",
            ));
        }
        deck.open_agent(window, &context, tool, &task, status)?;
    }
    Ok(())
}

pub(crate) fn local_tool(program: &str) -> Option<PathBuf> {
    glib::find_program_in_path(program).or_else(|| {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        [home.join(".local/bin"), home.join(".cargo/bin")]
            .into_iter()
            .map(|path| path.join(program))
            .find(|path| path.is_file())
    })
}

#[allow(deprecated)]
pub(crate) async fn show_sessions(
    window: &gtk::ApplicationWindow,
    deck: &Deck,
    report: &WorkSessions,
) -> bool {
    #[allow(deprecated)]
    fn line(parent: &gtk::Box, text: &str, dim: bool) {
        let label = gtk::Label::new(Some(&safe(text)));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_selectable(true);
        if dim {
            label.add_css_class("dim-label");
        }
        parent.append(&label);
    }
    let dialog = gtk::Dialog::builder()
        .transient_for(window)
        .modal(true)
        .title("Agent Sessions")
        .default_width(680)
        .default_height(425)
        .build();
    dialog.add_button("Refresh", gtk::ResponseType::Apply);
    dialog.add_button("Done", gtk::ResponseType::Close);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    list.set_margin_top(12);
    list.set_margin_bottom(12);
    list.set_margin_start(12);
    list.set_margin_end(12);
    line(&list, "Toimija · open and registered worktrees", true);
    if report.partial {
        line(&list, "Some sessions may be missing.", false);
    }
    for notice in &report.notices {
        line(&list, notice, true);
    }
    if report.sessions.is_empty() && !report.partial {
        line(&list, "No Toimija sessions in these worktrees.", true);
    }
    let mut first_jump = None;
    for (index, row) in report.sessions.iter().enumerate() {
        list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let summary = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let live = row.liveness == "active" && row.pid_check == "alive";
        let state = if row.liveness == "stale" {
            "Stale"
        } else if live {
            "Live"
        } else {
            "Unverified"
        };
        let agent = row
            .agent
            .first()
            .map(String::as_str)
            .unwrap_or("Unknown agent");
        line(&summary, &format!("{agent} · {state}"), false);
        if deck.session_tab(row).is_some() {
            let jump = gtk::Button::with_label("Jump to Tab");
            let dialog = dialog.downgrade();
            jump.connect_clicked(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.response(gtk::ResponseType::Other(index as u16));
                }
            });
            if first_jump.is_none() {
                first_jump = Some(jump.clone());
            }
            summary.append(&jump);
        } else {
            line(
                &summary,
                if live { "Outside Kajo" } else { "Not jumpable" },
                true,
            );
        }
        list.append(&summary);
        line(
            &list,
            row.intent.as_deref().unwrap_or("No intent declared"),
            false,
        );
        line(
            &list,
            &format!(
                "{} · {}",
                row.branch.as_deref().unwrap_or("No branch"),
                row.worktree
            ),
            true,
        );
        if !row.scope.is_empty() {
            line(&list, &format!("Scope: {}", row.scope.join(", ")), true);
        }
    }
    dialog.content_area().append(
        &gtk::ScrolledWindow::builder()
            .vexpand(true)
            .child(&list)
            .build(),
    );
    if let Some(button) = first_jump.as_ref() {
        gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(button));
    }
    let response = dialog.run_future().await;
    dialog.close();
    match response {
        gtk::ResponseType::Apply => true,
        gtk::ResponseType::Other(index) => report
            .sessions
            .get(index as usize)
            .is_some_and(|row| !deck.jump_to_session(row)),
        _ => false,
    }
}
