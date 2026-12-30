//! The bundled Workflow plugin, run as `kajo-workflow`: who works in a
//! repository (`toimija sessions --json`), the proof of each branch (`sykli
//! status --json`) and of the commit selected in the terminal (`sykli status
//! --commit`), the accepted knowledge (`ohjaa brief --knowledge-only`)
//! and the recorded token usage (`vessa stats --period day`).
//!
//! Its manifest, `plugins/workflow.json`, has Kajo find each tool and offer
//! only the commands whose tool is installed; the request carries each
//! tool's path. Data a tool could not give is shown as unknown, never as
//! zero or none, and a tool's own word that its report is partial (exit 4,
//! or Toimija's coverage) becomes the view's `partial`.

use crate::{
    plugin::{self, Action, Invocation, Mark, Row, Tone, View},
    workbench::{capture, Keep, ToolView, Watch},
    Error, Result,
};
use serde_json::Value;
use std::{
    env,
    path::{Path, PathBuf},
};

/// The most of a tool's JSON report the plugin reads: twice what a view can
/// show, and a bound on what a noisy tool can make it hold.
const REPORT_LIMIT: usize = 2 * plugin::REPLY_LIMIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Toimija,
    Sykli,
    Ohjaa,
    Vessa,
}

impl Tool {
    const ALL: [Self; 4] = [Self::Toimija, Self::Sykli, Self::Ohjaa, Self::Vessa];

    fn name(self) -> &'static str {
        match self {
            Self::Toimija => "toimija",
            Self::Sykli => "sykli",
            Self::Ohjaa => "ohjaa",
            Self::Vessa => "vessa",
        }
    }

    /// The command that reads this tool, as the manifest names it.
    fn command(self) -> &'static str {
        match self {
            Self::Toimija => "sessions",
            Self::Sykli => "proof",
            Self::Ohjaa => "briefing",
            Self::Vessa => "usage",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Toimija => "Toimija: Sessions",
            Self::Sykli => "Sykli: Proof Status",
            Self::Ohjaa => "Ohjaa: Briefing",
            Self::Vessa => "Vessa: Token Usage",
        }
    }
}

/// The command that asks Sykli about one commit, as the manifest names it.
const COMMIT_PROOF: &str = "commit-proof";
/// The command that shows the branches in progress (`toimija graph`).
const WORK: &str = "work";

pub fn invoke(request: Invocation) -> Result<View> {
    if request.version != plugin::VERSION {
        return Err(Error::new("Unsupported Workflow plugin protocol."));
    }
    // The fuller views (`workflow_views`).
    match request.command.as_str() {
        // The Machines plugin, of the same program (`plugins/machines.json`).
        "machines" => return crate::machines::page(&crate::machines::folder()?),
        "review-findings" => {
            let git = tool_path(&request, "git")?;
            let worktree = request
                .worktree
                .clone()
                .ok_or_else(|| Error::new("Run this from a tab in a Git worktree."))?;
            return crate::workflow_views::review_findings(
                &git,
                Path::new(&worktree),
                &request.input,
            );
        }
        "knowledge" => {
            let ohjaa = tool_path(&request, "ohjaa")?;
            let worktree = request
                .worktree
                .clone()
                .ok_or_else(|| Error::new("Run this from a tab in a Git worktree."))?;
            return Ok(crate::workflow_views::knowledge(
                &ohjaa,
                Path::new(&worktree),
            ));
        }
        "digest" => {
            let vessa = tool_path(&request, "vessa")?;
            // Like usage, the digest is per user, not per checkout.
            let home = env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
            return Ok(crate::workflow_views::digest(&vessa, &home));
        }
        _ => {}
    }
    if request.command == WORK {
        let toimija = tool_path(&request, "toimija")?;
        let git = tool_path(&request, "git")?;
        let worktree = request
            .worktree
            .ok_or_else(|| Error::new("Run this from a tab in a Git worktree."))?;
        return Ok(work(&toimija, &git, Path::new(&worktree)));
    }
    // The selection is terminal text: Git reads it below, only as the digits
    // of one commit's ID, before any tool sees it.
    let selected = (request.command == COMMIT_PROOF).then(|| {
        request
            .input
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_string()
    });
    let tool = match selected {
        Some(_) => Tool::Sykli,
        None => Tool::ALL
            .into_iter()
            .find(|tool| tool.command() == request.command)
            .ok_or_else(|| Error::new(format!("Unknown command {}.", request.command)))?,
    };
    let executable = request
        .tools
        .get(tool.name())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Error::new(format!("Kajo passed no path for {}.", tool.name())))?;
    // Each tool runs in the plugin's process group, which Kajo stops as one
    // at the command's deadline or when its view closes, and a terminal on
    // Ctrl-C: the tool and whatever it started go with the plugin.
    if tool == Tool::Vessa {
        // Usage is recorded per user, not per checkout.
        let home = env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        return Ok(text_view(tool, ToolView::Vessa.read(&executable, &home)?));
    }
    let worktree = request
        .worktree
        .ok_or_else(|| Error::new("Run this from a tab in a Git worktree."))?;
    let worktree = Path::new(&worktree);
    let mut text = format!("Worktree: {}", worktree.display());
    let mut title = tool.title();
    let compact = tool == Tool::Sykli && selected.is_none();
    let part = match (tool, &selected) {
        (Tool::Toimija, _) => sessions(&executable, worktree),
        (Tool::Sykli, Some(selected)) => {
            let commit = crate::core::resolve_commit(worktree, selected)?;
            title = "Sykli: Proof for Selected Commit";
            text.push_str(&format!("\nSelected: {}", selected.to_ascii_lowercase()));
            commit_proof(&executable, worktree, &commit)
        }
        (Tool::Sykli, None) => proof(&executable, worktree),
        _ => {
            let report = ToolView::Ohjaa.read(&executable, worktree)?;
            return Ok(text_view(tool, report));
        }
    };
    // The tool's own word that it is partial, or else what it could not give.
    let unknown = part.status.kept.iter().find(|row| row.label == "Unknown");
    let partial = part
        .partial
        .clone()
        .or_else(|| unknown.map(|row| row.detail.clone()));
    // Count the text and the partial reason as Kajo reads them: JSON, where a
    // quote, a backslash or a control character takes more bytes.
    let heading = serde_json::to_string(&text)?.len() + serde_json::to_string(&partial)?.len();
    // Reserve room for a reason Kajo may add itself.
    let reason = "Kajo shows the first rows only: 1000000 more did not fit in one view.";
    let (rows, cut) = fit(part, heading + reason.len());
    // Cut to fit is incomplete too: never a complete-looking view.
    let partial = partial.or_else(|| {
        (cut > 0)
            .then(|| format!("Kajo shows the first rows only: {cut} more did not fit in one view."))
    });
    Ok(View {
        title: title.into(),
        text,
        rows,
        partial,
        compact,
        focus: None,
    })
}

/// The absolute path Kajo passed for `tool`.
pub(crate) fn tool_path(request: &Invocation, tool: &str) -> Result<PathBuf> {
    request
        .tools
        .get(tool)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Error::new(format!("Kajo passed no path for {tool}.")))
}

/// What `executable` printed, trimmed, when it exits 0 within `limit` bytes.
fn text_of(executable: &Path, args: &[&str], directory: &Path, limit: usize) -> Option<String> {
    let output = capture(
        executable,
        args,
        directory,
        Keep::First,
        limit,
        Watch::Caller,
    )
    .ok()?;
    (output.code == Some(0) && !output.truncated)
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// A mark within Kajo's limits.
pub(crate) fn mark(text: &str, tone: Tone) -> Mark {
    let mut text = clip(text, plugin::MARK_BYTES);
    if text.trim().is_empty() {
        text = "unknown".into();
    }
    Mark { text, tone }
}

/// Graph columns the Work view draws.
const WORK_COLUMNS: usize = 16;
/// Commits of the branches in progress read to link their tips.
const WORK_COMMITS: &str = "5000";

/// What Toimija says of a tip's proof, as a mark.
fn proof_mark(proof: &Value) -> Mark {
    match proof["state"].as_str() {
        Some("passed") => mark("proven", Tone::Good),
        Some("failed") => mark("proof failed", Tone::Bad),
        Some("not_run") => mark("not proven", Tone::Warn),
        Some("no_gate") => mark("no gate", Tone::Quiet),
        Some("other") => mark(&text(&proof["detail"]), Tone::Quiet),
        _ => mark("proof unknown", Tone::Quiet),
    }
}

/// What Toimija says of a tip's review, as a mark.
fn review_mark(review: &Value) -> Mark {
    match review.as_str() {
        Some("fine") => mark("review fine", Tone::Good),
        Some("look") => mark("review: look", Tone::Warn),
        Some("blocking") => mark("blocking", Tone::Bad),
        Some("overruled") => mark("overruled", Tone::Quiet),
        Some("stale") => mark("review stale", Tone::Warn),
        Some("none") => mark("no review", Tone::Quiet),
        Some("unreadable") => mark("review unreadable", Tone::Warn),
        _ => mark("review unknown", Tone::Quiet),
    }
}

/// What Toimija says of a person's approval, as a mark, where one is asked.
fn approval_mark(approval: &Value) -> Option<Mark> {
    match approval["state"].as_str()? {
        "needed" => Some(mark("needs you", Tone::Warn)),
        "stale" => Some(mark("approve again", Tone::Warn)),
        _ => Some(mark("approval unknown", Tone::Quiet)),
    }
}

/// A Work view that could not be read: one row that says why, and partial.
fn unknown_work(worktree: &Path, why: &str) -> View {
    let detail = clip(why, plugin::PARTIAL_BYTES);
    View {
        title: "Toimija: Work".into(),
        text: format!("Worktree: {}", worktree.display()),
        rows: vec![row("Work · toimija", "Unknown", &detail)],
        partial: Some(detail),
        compact: true,
        focus: None,
    }
}

/// The branches in progress in `worktree`'s clone, as `toimija graph`
/// reports them against origin's default branch: each tip with its
/// branches, who is working there, its proof and review, and what waits
/// for a person, laid out as a graph of the tips (a branch stacked on
/// another joins it; the others meet at the base).
fn work(toimija: &Path, git: &Path, worktree: &Path) -> View {
    let base = text_of(
        git,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
        worktree,
        4096,
    )
    .filter(|base| !base.is_empty());
    let mut args = vec!["graph", "--json"];
    if let Some(base) = &base {
        args.extend(["--base", base.as_str()]);
    }
    let report = match tool_json("toimija", toimija, &args, worktree) {
        Ok(report)
            if matches!(report.code, Some(0 | 4))
                && report.json["schema"] == "toimija-graph.v1" =>
        {
            report
        }
        Ok(report) => {
            let (code, said) = (exit(report.code), said(&report.stderr));
            let schema = &report.json["schema"];
            return unknown_work(
                worktree,
                &format!("toimija exited with {code}, schema {schema}{said}"),
            );
        }
        Err(why) => return unknown_work(worktree, &why),
    };
    let Some(lines) = report.json["lines"].as_array() else {
        return unknown_work(worktree, "toimija's report has no lines");
    };

    let shown_base = report.json["base"]
        .as_str()
        .map(str::to_string)
        .or(base.clone())
        .unwrap_or_else(|| "unknown".into());
    // The base is the tip at the base's commit, however Toimija draws it.
    let spec = format!("{shown_base}^{{commit}}");
    let base_from_git = text_of(
        git,
        &["rev-parse", "--verify", "--quiet", &spec],
        worktree,
        4096,
    )
    .filter(|commit| !commit.is_empty());
    let mut tips: Vec<(&Value, bool)> = lines
        .iter()
        .filter(|line| line["tip"].is_object())
        .map(|line| {
            let tip = &line["tip"];
            let at_base = base_from_git
                .as_deref()
                .is_some_and(|base| tip["commit"].as_str() == Some(base));
            (tip, line["graph"] == "base" || at_base)
        })
        .collect();
    // Toimija may leave the base out; read it from Git, so the branches
    // still meet somewhere. It is not added when Git cannot name it.
    let read_base = (!tips.iter().any(|(_, is_base)| *is_base))
        .then(|| {
            let commit = base_from_git.clone()?;
            let subject = text_of(
                git,
                &["log", "-1", "--format=%s", &commit, "--"],
                worktree,
                64 * 1024,
            )
            .unwrap_or_default();
            Some(
                serde_json::json!({"commit": commit, "branches": [shown_base], "subject": subject}),
            )
        })
        .flatten();
    tips.extend(read_base.iter().map(|tip| (tip, true)));
    // The base comes last, wherever Toimija lists it: every branch is laid
    // out above the commit it is measured against, so each lane can end there.
    tips.sort_by_key(|(_, is_base)| *is_base);
    let commit_of = |tip: &Value| tip["commit"].as_str().unwrap_or_default().to_string();
    let base_commit = tips
        .iter()
        .find(|(_, is_base)| *is_base)
        .map(|(tip, _)| commit_of(tip));
    // The first parent of each commit of the branches in progress: one walk.
    let ids: Vec<String> = tips
        .iter()
        .map(|(tip, _)| commit_of(tip))
        .filter(|id| !id.is_empty())
        .collect();
    let mut walk = vec!["log", "--topo-order", "--format=%H %P", "-n", WORK_COMMITS];
    walk.extend(ids.iter().map(String::as_str));
    let not_base = base_commit.as_ref().map(|base| format!("^{base}"));
    walk.extend(not_base.as_deref());
    walk.push("--");
    let walked = text_of(git, &walk, worktree, 2 * 1024 * 1024).unwrap_or_default();
    // A walk that read as many commits as it may was likely cut short: a
    // tip past it is drawn without its link, and the view says so.
    let walk_cut = walked.lines().count() >= WORK_COMMITS.parse::<usize>().unwrap_or(usize::MAX);
    let first_parent: std::collections::HashMap<String, String> = walked
        .lines()
        .filter_map(|line| {
            let mut ids = line.split_ascii_whitespace();
            Some((ids.next()?.to_string(), ids.next()?.to_string()))
        })
        .collect();
    let tip_ids: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    // A tip joins the nearest tip on its first-parent line, or the base.
    let joins = |id: &str| -> Option<String> {
        let mut at = first_parent.get(id)?;
        for _ in 0..first_parent.len() {
            if tip_ids.contains(at.as_str()) {
                return Some(at.clone());
            }
            match first_parent.get(at) {
                Some(next) => at = next,
                None => break,
            }
        }
        base_commit.clone()
    };
    let parents: Vec<Vec<String>> = tips
        .iter()
        .map(|(tip, is_base)| {
            if *is_base {
                Vec::new()
            } else {
                joins(&commit_of(tip)).into_iter().collect()
            }
        })
        .collect();
    let commits: Vec<crate::graph::Commit<'_>> = ids
        .iter()
        .zip(&parents)
        .map(|(id, parents)| crate::graph::Commit { id, parents })
        .collect();
    // Each branch keeps its own line down to the base: joined early,
    // independent branches would read as a chain.
    let cells = crate::graph::layout_meeting_at_parents(&commits, WORK_COLUMNS);
    let here = text_of(
        git,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        worktree,
        4096,
    );
    let (mut working, mut waiting, mut in_progress, mut tips_in_progress) = (0, 0, 0, 0);
    let mut focus = None;
    let mut rows = Vec::new();
    for (((tip, is_base), cell), index) in tips.iter().zip(cells).zip(0..) {
        let commit = commit_of(tip);
        let branches: Vec<String> = tip["branches"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        let current = here.as_ref().is_some_and(|here| branches.contains(here));
        if current {
            focus = Some(index);
        }
        let tone = if *is_base {
            Tone::Quiet
        } else if current {
            Tone::Accent
        } else {
            Tone::Plain
        };
        let sessions = tip["sessions"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut detail = commit.get(..12).unwrap_or(&commit).to_string();
        // Status first: branch names take the room that is left, so a mark
        // such as `needs you` is never crowded out.
        let mut status = Vec::new();
        if *is_base {
            status.push(mark("base", Tone::Quiet));
            detail.push_str(" · the base the branches are measured against");
        } else {
            // Toimija groups the branches at one commit into one tip.
            in_progress += branches.len().max(1);
            tips_in_progress += 1;
            // Sessions and approvals belong to the tip: Toimija pools them
            // across the branches at one commit, so they are counted by tip.
            if !sessions.is_empty() {
                working += 1;
                status.push(mark(&format!("{} working", sessions.len()), Tone::Accent));
            }
            status.push(proof_mark(&tip["proof"]));
            status.push(review_mark(&tip["review"]));
            if let Some(approval) = approval_mark(&tip["approval"]) {
                if tip["approval"]["state"] == "needed" || tip["approval"]["state"] == "stale" {
                    waiting += 1;
                }
                status.push(approval);
            }
            if matches!(tip["proof"]["state"].as_str(), Some("unknown" | "other")) {
                detail.push_str(&format!(" · proof: {}", text(&tip["proof"]["detail"])));
            }
            for session in sessions {
                detail.push_str(&format!(
                    " · {} · {} · {} · {}",
                    text(&session["agent"]),
                    text(&session["liveness"]),
                    text(&session["worktree"]),
                    text(&session["intent"])
                ));
            }
            let waits: Vec<String> = tip["approval"]["waits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect();
            if !waits.is_empty() {
                detail.push_str(&format!(" · waits for a person: {}", waits.join(", ")));
            }
        }
        let room = plugin::MARK_LIMIT.saturating_sub(status.len()).max(1);
        let mut marks: Vec<Mark> = if branches.len() <= room {
            branches.iter().map(|branch| mark(branch, tone)).collect()
        } else {
            let shown = room.saturating_sub(1).max(1);
            let mut names: Vec<Mark> = branches
                .iter()
                .take(shown)
                .map(|branch| mark(branch, tone))
                .collect();
            names.push(mark(
                &format!("+{} more", branches.len() - shown),
                Tone::Quiet,
            ));
            names
        };
        marks.extend(status);
        marks.truncate(plugin::MARK_LIMIT);
        let mut item = row("Work", &text(&tip["subject"]), &detail);
        item.marks = marks;
        item.graph = Some(cell);
        if !*is_base && !commit.is_empty() {
            item.actions.push(Action {
                command: COMMIT_PROOF.into(),
                label: "Proof for This Commit".into(),
                input: Value::from(commit.clone()),
            });
        }
        rows.push(item);
    }
    rows.truncate(plugin::ROW_LIMIT);
    let warnings: Vec<String> = report.json["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(text)
        .collect();
    // Every reason the view may be incomplete, Toimija's own words first.
    let mut notes = Vec::new();
    if !warnings.is_empty() {
        notes.push(format!(
            "toimija could not read everything: {}",
            warnings.join("; ")
        ));
    } else if report.code == Some(4) {
        notes.push("toimija could see only part of the clone (exit 4).".into());
    }
    if walk_cut {
        notes.push(format!(
            "Kajo read the first {WORK_COMMITS} commits of the branches in progress; a tip past them is drawn without its link."
        ));
    }
    let partial = (!notes.is_empty()).then(|| clip(&notes.join(" "), plugin::PARTIAL_BYTES));
    let plural = |count: usize, one: &str, many: &str| {
        if count == 1 {
            format!("1 {one}")
        } else {
            format!("{count} {many}")
        }
    };
    let mut summary = format!("Worktree: {}\n", worktree.display());
    if in_progress == 0 && partial.is_some() {
        summary.push_str("No branch in progress that toimija could read.");
    } else if in_progress == 0 {
        summary.push_str(&format!("Nothing in progress against {shown_base}."));
    } else {
        // Branches and tips differ where branches share a commit: say both.
        let at = if tips_in_progress == in_progress {
            String::new()
        } else {
            format!(", at {}", plural(tips_in_progress, "tip", "tips"))
        };
        // With a partial report, zero is only what Toimija could see.
        let seen = if partial.is_some() {
            " that toimija could see"
        } else {
            ""
        };
        let working = if working == 0 && seen.is_empty() {
            "nobody working there now".to_string()
        } else if working == 0 {
            format!("nobody working{seen}")
        } else {
            format!("someone working at {}", plural(working, "tip", "tips"))
        };
        let waiting = if waiting == 0 && seen.is_empty() {
            "nothing waiting for you".to_string()
        } else if waiting == 0 {
            format!("nothing waiting{seen}")
        } else {
            format!("{} waiting for you", plural(waiting, "tip", "tips"))
        };
        summary.push_str(&format!(
            "{} in progress against {shown_base}{at} · {working} · {waiting}",
            plural(in_progress, "branch", "branches")
        ));
    }
    if base.is_none() {
        summary.push_str(&format!(
            "\norigin has no default branch here; toimija's own base ({shown_base}) is used."
        ));
    }
    View {
        title: "Toimija: Work".into(),
        text: summary,
        rows,
        partial,
        compact: true,
        focus,
    }
}

/// A text report; exit 4 is the tool's word that it could see only part.
fn text_view(tool: Tool, (view, code, cut): (crate::ViewData, Option<i32>, bool)) -> View {
    View {
        title: view.title,
        text: view.text,
        partial: match code {
            // Complete as the tool gave it, unless Kajo had to cut it.
            Some(0) => cut.then(|| {
                format!(
                    "Kajo shows only part of {}'s output: more than 128 KiB.",
                    tool.name()
                )
            }),
            Some(4) => Some(format!(
                "{} could see only part of what it reports (exit 4); its messages come first.",
                tool.name()
            )),
            // A failure, or a signal: whatever it printed is all there is.
            code => Some(format!(
                "{} exited with {}; its messages come first.",
                tool.name(),
                exit(code)
            )),
        },
        ..View::default()
    }
}

/// What one tool said: status notices (unknown, partial coverage, none),
/// its warnings, and its list.
#[derive(Default)]
struct Part {
    status: Rows,
    warnings: Rows,
    list: Rows,
    /// Why the list may be incomplete.
    partial: Option<String>,
    /// Notices and tool lines cut to fit a row.
    cut: usize,
}

/// Rows in order, the first of them only: as many as one reply could show.
/// The rest are counted, never held, so a report of many small entries
/// cannot fill memory.
#[derive(Default)]
struct Rows {
    kept: Vec<Row>,
    bytes: usize,
    /// Rows after the kept ones.
    dropped: usize,
}

impl Rows {
    fn push(&mut self, row: Row) {
        let size = size(&row);
        if self.dropped == 0
            && self.kept.len() < plugin::ROW_LIMIT
            && self.bytes + size <= plugin::REPLY_LIMIT
        {
            self.bytes += size;
            self.kept.push(row);
        } else {
            self.dropped += 1;
        }
    }
}

/// A row's bytes in a reply: its JSON and a separator.
pub(crate) fn size(row: &Row) -> usize {
    serde_json::to_string(row).map_or(plugin::REPLY_LIMIT, |json| json.len()) + 1
}

impl Part {
    /// A notice in `group`; warnings are kept apart from status notices.
    fn notice(&mut self, group: &str, label: &str, detail: &str) {
        self.cut += usize::from(detail.len() > plugin::DETAIL_BYTES);
        let notice = row(group, label, detail);
        match label {
            "Warning" => self.warnings.push(notice),
            _ => self.status.push(notice),
        }
    }

    /// Each line `tool` wrote on stderr beside a report it could give, kept
    /// and cut with its warnings, and a notice if Kajo could not keep them all.
    fn said(&mut self, group: &str, tool: &str, report: &Report) {
        let label = format!("{tool} said");
        let lines = report.stderr.lines().map(str::trim);
        for line in lines.filter(|line| !line.is_empty()) {
            self.cut += usize::from(line.len() > plugin::DETAIL_BYTES);
            self.warnings.push(row(group, &label, line));
        }
        // Like partial coverage, kept ahead of every warning.
        if report.stderr_cut {
            let detail = "More on stderr than Kajo keeps (128 KiB); the rest is not shown.";
            self.status.push(row(group, &label, detail));
            self.partial.get_or_insert_with(|| detail.to_string());
        }
    }
}

/// The rows that fit Kajo's limits: status notices first, then warnings,
/// then the list; the last rows count the warnings and other rows left out.
/// Also says how many were left out.
fn fit(part: Part, heading: usize) -> (Vec<Row>, usize) {
    let Part {
        status,
        warnings,
        list,
        partial: _,
        cut: _,
    } = part;
    // Rows a part did not hold could never be shown: count them as cut.
    let mut warnings_cut = warnings.dropped;
    let mut rows_cut = status.dropped + list.dropped;
    let ordered = status
        .kept
        .into_iter()
        .map(|row| (false, row))
        .chain(warnings.kept.into_iter().map(|row| (true, row)))
        .chain(list.kept.into_iter().map(|row| (false, row)));
    // Leave room for the title, the text and the two rows that count cuts.
    let mut used = heading + 1024;
    let mut full = false;
    let mut rows = Vec::new();
    for (warning, row) in ordered {
        if !full {
            used += size(&row);
            full = rows.len() == plugin::ROW_LIMIT - 2 || used > plugin::REPLY_LIMIT;
            if !full {
                rows.push(row);
                continue;
            }
        }
        if warning {
            warnings_cut += 1;
        } else {
            rows_cut += 1;
        }
    }
    if warnings_cut > 0 {
        let detail = format!("{warnings_cut} warnings not shown");
        rows.push(self::row("Kajo", "Warnings not shown", &detail));
    }
    if rows_cut > 0 {
        let detail = format!("{rows_cut} not shown");
        rows.push(self::row("Kajo", "More rows", &detail));
    }
    (rows, warnings_cut + rows_cut)
}

/// What a tool gave: its exit code, its JSON and what it wrote on stderr.
pub(crate) struct Report {
    pub(crate) code: Option<i32>,
    pub(crate) json: Value,
    pub(crate) stderr: String,
    /// The tool wrote more on stderr than `stderr` holds.
    pub(crate) stderr_cut: bool,
}

/// Run a tool in `directory` and read its JSON, at most `REPORT_LIMIT` bytes.
pub(crate) fn tool_json(
    tool: &str,
    executable: &Path,
    args: &[&str],
    directory: &Path,
) -> std::result::Result<Report, String> {
    let output = capture(
        executable,
        args,
        directory,
        Keep::First,
        REPORT_LIMIT,
        Watch::Caller,
    )
    .map_err(|error| format!("Could not run {tool}: {error}"))?;
    let code = output.code;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.truncated {
        // Keep the exit code: 4 is the tool's own word that it is partial.
        let limit = REPORT_LIMIT / (1024 * 1024);
        return Err(format!(
            "{tool}'s report is over {limit} MiB (exit {}){}",
            exit(code),
            said(&stderr)
        ));
    }
    let json = serde_json::from_slice(&output.stdout).map_err(|_| {
        format!(
            "{tool} printed no JSON (exit {}){}",
            exit(code),
            said(&stderr)
        )
    })?;
    Ok(Report {
        code,
        json,
        stderr,
        stderr_cut: output.stderr_truncated,
    })
}

pub(crate) fn exit(code: Option<i32>) -> String {
    code.map_or_else(|| "signal".into(), |code| code.to_string())
}

/// Stderr as ": <text>", trimmed and at most 1 KiB, or nothing when empty.
pub(crate) fn said(stderr: &str) -> String {
    let text = stderr.trim();
    if text.is_empty() {
        return String::new();
    }
    let mut kept = clip(text, 1024);
    if kept.len() < text.len() {
        kept.push('…');
    }
    format!(": {kept}")
}

fn sessions(toimija: &Path, worktree: &Path) -> Part {
    const GROUP: &str = "Sessions · toimija";
    let mut part = Part::default();
    let (code, report) = match tool_json("toimija", toimija, &["sessions", "--json"], worktree) {
        Ok(
            report @ Report {
                code: Some(0 | 4), ..
            },
        ) => {
            part.said(GROUP, "toimija", &report);
            (report.code, report.json)
        }
        Ok(report) => {
            let (code, said) = (exit(report.code), said(&report.stderr));
            part.notice(
                GROUP,
                "Unknown",
                &format!("toimija exited with {code}{said}"),
            );
            return part;
        }
        Err(why) => {
            part.notice(GROUP, "Unknown", &why);
            return part;
        }
    };
    // Exit 4 or a coverage other than "available": some sessions may be missing.
    let partial = code == Some(4) || report["coverage"]["status"] != "available";
    if partial {
        // Keep toimija's own reason and exit code; the plugin itself exits 0
        // for Kajo to show its view.
        let reason = report["coverage"]["reason"].as_str();
        let reason = reason.unwrap_or("toimija gave no reason");
        // Clip the reason, not the exit code, to fit.
        let exit = format!(" (exit {})", exit(code));
        let reason = clip(reason, plugin::PARTIAL_BYTES - exit.len());
        part.partial = Some(format!("{reason}{exit}"));
    }
    let mut notice = |label: &str, detail: &str| part.notice(GROUP, label, detail);
    for warning in report["warnings"].as_array().into_iter().flatten() {
        notice("Warning", &text(&warning["message"]));
    }
    // A list that is missing or not a list is unknown, never none. toimija
    // leaves `elsewhere` out when it is empty, so only an absent key means
    // none there; null or any other value is unknown.
    let here = report["sessions"].as_array().map(Vec::as_slice);
    let elsewhere = match report.get("elsewhere") {
        None => Some(&[][..]),
        Some(value) => value.as_array().map(Vec::as_slice),
    };
    if here.is_none() {
        notice(
            "Unknown",
            "toimija's report has no list of this worktree's sessions",
        );
    }
    if elsewhere.is_none() {
        notice(
            "Unknown",
            "toimija's report has no list of sessions in other worktrees or naming this one in scope",
        );
    }
    let complete = here.is_some() && elsewhere.is_some();
    let (here, elsewhere) = (here.unwrap_or_default(), elsewhere.unwrap_or_default());
    if complete && !partial && here.is_empty() && elsewhere.is_empty() {
        notice("No sessions", "toimija lists none for this repository");
    }
    // This worktree's sessions, then those in the clone's other worktrees or
    // started outside any repository with this one in scope.
    for session in here.iter().chain(elsewhere) {
        let label = format!(
            "{} · {}",
            text(&session["agent"][0]),
            text(&session["intent"])
        );
        let detail = format!(
            "{} · branch {} · {}",
            text(&session["liveness"]),
            text(&session["branch"]),
            text(&session["worktree"])
        );
        let mut item = row(GROUP, &label, &detail);
        let liveness = text(&session["liveness"]);
        let tone = match liveness.as_str() {
            "active" => Tone::Good,
            "stale" | "gone" => Tone::Warn,
            _ => Tone::Quiet,
        };
        item.marks = vec![
            mark(&text(&session["agent"][0]), Tone::Accent),
            mark(&liveness, tone),
        ];
        part.list.push(item);
    }
    part
}

fn proof(sykli: &Path, worktree: &Path) -> Part {
    const GROUP: &str = "Proof · sykli";
    let mut part = Part::default();
    let report = match tool_json("sykli", sykli, &["status", "--json"], worktree) {
        Ok(report)
            if matches!(report.code, Some(0 | 4))
                && report.json["schema"] == "sykli-branch-status.v1" =>
        {
            part.said(GROUP, "sykli", &report);
            if report.code == Some(4) {
                part.partial = Some("sykli could see only part of the proof (exit 4).".into());
            }
            report.json
        }
        Ok(report) => {
            let (code, said) = (exit(report.code), said(&report.stderr));
            let schema = &report.json["schema"];
            let detail = format!("sykli exited with {code}, schema {schema}{said}");
            part.notice(GROUP, "Unknown", &detail);
            return part;
        }
        Err(why) => {
            part.notice(GROUP, "Unknown", &why);
            return part;
        }
    };
    let branches = report["branches"].as_array();
    let names: Vec<String> = branches
        .into_iter()
        .flatten()
        .map(|branch| text(&branch["branch"]))
        .collect();
    // A warning about one branch (`<branch>: ...`) goes with that branch,
    // in its detail; the others stay rows of their own. None is dropped.
    let mut about: std::collections::HashMap<&str, Vec<String>> = Default::default();
    for warning in report["warnings"].as_array().into_iter().flatten() {
        let warning = text(warning);
        let owner = names
            .iter()
            .filter(|name| warning.starts_with(&format!("{name}: ")))
            .max_by_key(|name| name.len());
        match owner {
            Some(name) => about
                .entry(name.as_str())
                .or_default()
                .push(warning[name.len() + 2..].to_string()),
            None => part.notice(GROUP, "Warning", &warning),
        }
    }
    let Some(branches) = branches else {
        part.notice(GROUP, "Unknown", "sykli's report has no list of branches");
        return part;
    };
    for branch in branches {
        let name = text(&branch["branch"]);
        let commit = text(&branch["commit"]);
        // The branch once; its proof, review and approval are its marks.
        let mut detail = format!(
            "{} · {} ahead, {} behind",
            commit.get(..12).unwrap_or(&commit),
            text(&branch["ahead"]),
            text(&branch["behind"])
        );
        for warning in about.get(name.as_str()).into_iter().flatten() {
            detail.push_str(&format!(" · sykli: {warning}"));
        }
        let mut item = row(GROUP, &name, &detail);
        crate::workflow_views::sykli_branch(&mut item, branch);
        part.list.push(item);
    }
    part
}

/// What Sykli keeps for `commit`, a full commit ID, in `worktree`: its
/// verdict, what that verdict establishes, and each run of the commit's
/// tree. Sykli reads Git without replacement refs, as Kajo resolved the
/// commit (`capture` sets that for every tool).
fn commit_proof(sykli: &Path, worktree: &Path, commit: &str) -> Part {
    const GROUP: &str = "Proof · sykli";
    let mut part = Part::default();
    let args = ["status", "--commit", commit, "--json"];
    let report = match tool_json("sykli", sykli, &args, worktree) {
        Ok(report)
            if report.code == Some(0) && report.json["schema"] == "sykli-commit-status.v1" =>
        {
            part.said(GROUP, "sykli", &report);
            report.json
        }
        // Exit 2 is sykli's word that it cannot say, such as no such commit.
        Ok(report) => {
            let (code, said) = (exit(report.code), said(&report.stderr));
            let schema = &report.json["schema"];
            let detail = format!("sykli exited with {code}, schema {schema}{said}");
            part.notice(GROUP, "Unknown", &detail);
            return part;
        }
        Err(why) => {
            part.notice(GROUP, "Unknown", &why);
            return part;
        }
    };
    // The answer must be about that commit, whatever sykli resolved.
    let answered = text(&report["commit"]);
    if answered != commit {
        let detail = format!("sykli answered about commit {answered}, not {commit}");
        part.notice(GROUP, "Unknown", &detail);
        return part;
    }
    // A missing verdict or list is unknown, never none.
    if !report["verdict"].is_string() {
        part.notice(GROUP, "Unknown", "sykli's report has no verdict");
    }
    let runs = report["runs"].as_array();
    if runs.is_none() {
        part.notice(GROUP, "Unknown", "sykli's report has no list of runs");
    }
    // Runs sykli could not read: those it lists apart, and those it lists
    // among the runs as unreadable.
    let listed = runs.into_iter().flatten();
    let listed = listed.filter(|run| run["state"] == "unreadable").count();
    let apart = report["unreadable_runs"].as_array();
    if apart.is_none() {
        part.notice(
            GROUP,
            "Unknown",
            "sykli's report has no list of runs it could not read",
        );
    }
    // Those listed apart have no readable first record, so no known tree.
    let apart = apart.map(Vec::as_slice).unwrap_or_default();
    let runs_word = |count: usize| if count == 1 { "run" } else { "runs" };
    let mut unread = Vec::new();
    if listed > 0 {
        let runs = runs_word(listed);
        unread.push(format!(
            "sykli could not read {listed} {runs} of this commit's tree."
        ));
    }
    if !apart.is_empty() {
        let (count, runs) = (apart.len(), runs_word(apart.len()));
        let they = if count == 1 { "it is" } else { "they are" };
        unread.push(format!(
            "sykli could not read {count} {runs}, so cannot tell whether {they} of this commit's tree."
        ));
    }
    if !unread.is_empty() {
        part.partial = Some(unread.join(" "));
    }
    for kind in ["current", "historical"] {
        if !report[kind].is_array() {
            let detail = format!("sykli's report has no list of {kind} receipts");
            part.notice(GROUP, "Unknown", &detail);
        }
    }
    // Rows too long for Kajo's limits are cut, and counted with the notices
    // and tool lines cut above.
    let mut cut = part.cut;
    let mut list = |label: &str, detail: &str| {
        if label.len() > plugin::ROW_LABEL_BYTES || detail.len() > plugin::DETAIL_BYTES {
            cut += 1;
        }
        part.list.push(row(GROUP, label, detail));
    };
    list("Commit", commit);
    let verdict = format!(
        "{} · contract {}",
        text(&report["verdict"]),
        text(&report["contract"]["path"])
    );
    list("Verdict", &verdict);
    if !report["conflict"].is_null() {
        list("Conflict", &words(&report["conflict"]));
    }
    let count = |key: &str| {
        let receipts = report[key].as_array();
        receipts.map_or_else(|| "unknown".into(), |receipts| receipts.len().to_string())
    };
    let receipts = format!(
        "{} current · {} historical",
        count("current"),
        count("historical")
    );
    list("Receipts", &receipts);
    // Sykli's own account of what the verdict does and does not establish.
    list("Sykli establishes", &text(&report["trust"]));
    for run in runs.into_iter().flatten() {
        let id = text(&run["run"]);
        let label = format!(
            "Run {} · {} · {}",
            clip(&id, 12),
            text(&run["state"]),
            text(&run["outcome"])
        );
        let tasks = run["tasks"].as_array().map_or_else(
            || "tasks unknown".to_string(),
            |tasks| {
                // More than one attempt is shown: a pass after a lost or
                // interrupted attempt is not a first-attempt pass.
                let task = |task: &Value| {
                    let attempts = task["attempts"].as_array().map(Vec::as_slice);
                    let attempts = match attempts.unwrap_or_default() {
                        [_, _, ..] => {
                            let all: Vec<_> = task["attempts"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(text)
                                .collect();
                            format!(" (attempts: {})", all.join(", "))
                        }
                        _ => String::new(),
                    };
                    format!("{} {}{attempts}", text(&task["name"]), text(&task["state"]))
                };
                match tasks.as_slice() {
                    // Sykli lists none for a run it could not read.
                    [] if run["state"] == "unreadable" => "tasks unknown".into(),
                    [] => "no tasks listed".into(),
                    tasks => tasks.iter().map(task).collect::<Vec<_>>().join(" · "),
                }
            },
        );
        let dirty = if run["dirty"] == true {
            "dirty checkout · "
        } else {
            ""
        };
        list(&label, &format!("{dirty}{tasks}"));
    }
    // Sykli's own reason for each run it could not read.
    for run in apart {
        let label = format!(
            "Run {} · unreadable, tree unknown",
            clip(&text(&run["run"]), 12)
        );
        list(&label, &text(&run["error"]));
    }
    // Each receipt as sykli judged it, and why one is not current evidence.
    for kind in ["current", "historical"] {
        for receipt in report[kind].as_array().into_iter().flatten() {
            let label = format!("Receipt {} · {kind}", clip(&text(&receipt["digest"]), 12));
            let recorded = match receipt["recorded"].as_bool() {
                Some(true) => "recorded by its run",
                Some(false) => "not recorded by a run",
                None => "recorded unknown",
            };
            let mut detail = format!(
                "{} · {} · {recorded}",
                text(&receipt["judgement"]),
                text(&receipt["outcome"])
            );
            if !receipt["refusal"].is_null() {
                detail.push_str(&format!(" · {}", words(&receipt["refusal"])));
            }
            list(&label, &detail);
        }
    }
    if cut > 0 {
        let rows = if cut == 1 { "row" } else { "rows" };
        let why = format!("Kajo cut {cut} {rows} that did not fit; each says where.");
        // After sykli's own reason, when it gave one.
        part.partial = Some(match part.partial.take() {
            Some(reason) => format!("{reason} {why}"),
            None => why,
        });
    }
    part
}

/// A value in sykli's words: its text, or its JSON when it is not text.
fn words(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

/// A field as text. Anything missing or null is "unknown".
pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => "unknown".into(),
    }
}

/// One row within Kajo's limits.
pub(crate) fn row(group: &str, label: &str, detail: &str) -> Row {
    Row {
        group: clip(group, plugin::GROUP_BYTES),
        label: marked(label, plugin::ROW_LABEL_BYTES, "[cut at 4 KiB]"),
        detail: marked(detail, plugin::DETAIL_BYTES, "[cut at 8 KiB]"),
        lanes: Vec::new(),
        graph: None,
        marks: Vec::new(),
        actions: Vec::new(),
    }
}

/// `text` within `bytes`, ending with `" … " + note` when Kajo cut it.
fn marked(text: &str, bytes: usize, note: &str) -> String {
    let kept = clip(text, bytes);
    if kept.len() == text.len() {
        return kept;
    }
    let suffix = format!(" … {note}");
    format!("{}{suffix}", clip(text, bytes - suffix.len()))
}

/// At most `bytes` of `text`, whole characters, with control characters as
/// spaces.
pub(crate) fn clip(text: &str, bytes: usize) -> String {
    let mut clipped = String::new();
    for ch in text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
    {
        if clipped.len() + ch.len_utf8() > bytes {
            break;
        }
        clipped.push(ch);
    }
    clipped
}
