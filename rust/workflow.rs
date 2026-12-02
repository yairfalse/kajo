//! The bundled Workflow plugin, run as `kajo-workflow`: who works in a
//! repository (`toimija sessions --json`), the proof of each branch (`sykli
//! status --json`), the accepted knowledge (`ohjaa brief --knowledge-only`)
//! and the recorded token usage (`vessa stats --period day`).
//!
//! Its manifest, `plugins/workflow.json`, has Kajo find each tool and offer
//! only the commands whose tool is installed; the request carries each
//! tool's path. Data a tool could not give is shown as unknown, never as
//! zero or none, and a tool's own word that its report is partial (exit 4,
//! or Toimija's coverage) becomes the view's `partial`.

use crate::{
    plugin::{self, Invocation, Row, View},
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

pub fn invoke(request: Invocation) -> Result<View> {
    if request.version != plugin::VERSION {
        return Err(Error::new("Unsupported Workflow plugin protocol."));
    }
    let tool = Tool::ALL
        .into_iter()
        .find(|tool| tool.command() == request.command)
        .ok_or_else(|| Error::new(format!("Unknown command {}.", request.command)))?;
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
    let part = match tool {
        Tool::Toimija => sessions(&executable, worktree),
        Tool::Sykli => proof(&executable, worktree),
        _ => {
            let report = ToolView::Ohjaa.read(&executable, worktree)?;
            return Ok(text_view(tool, report));
        }
    };
    let text = format!("Worktree: {}", worktree.display());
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
        title: tool.title().into(),
        text,
        rows,
        partial,
        compact: false,
    })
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
fn size(row: &Row) -> usize {
    serde_json::to_string(row).map_or(plugin::REPLY_LIMIT, |json| json.len()) + 1
}

impl Part {
    /// A notice in `group`; warnings are kept apart from status notices.
    fn notice(&mut self, group: &str, label: &str, detail: &str) {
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
struct Report {
    code: Option<i32>,
    json: Value,
    stderr: String,
    /// The tool wrote more on stderr than `stderr` holds.
    stderr_cut: bool,
}

/// Run a tool in `directory` and read its JSON, at most `REPORT_LIMIT` bytes.
fn tool_json(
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

fn exit(code: Option<i32>) -> String {
    code.map_or_else(|| "signal".into(), |code| code.to_string())
}

/// Stderr as ": <text>", trimmed and at most 1 KiB, or nothing when empty.
fn said(stderr: &str) -> String {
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
        part.list.push(row(GROUP, &label, &detail));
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
    let mut notice = |label: &str, detail: &str| part.notice(GROUP, label, detail);
    for warning in report["warnings"].as_array().into_iter().flatten() {
        notice("Warning", &text(warning));
    }
    let Some(branches) = report["branches"].as_array() else {
        notice("Unknown", "sykli's report has no list of branches");
        return part;
    };
    for branch in branches {
        let current = if branch["current"] == true {
            " (checked out)"
        } else {
            ""
        };
        let label = format!("{}{current}", text(&branch["branch"]));
        let detail = format!(
            "proof {} · review {} · {} ahead, {} behind",
            text(&branch["proof"]),
            text(&branch["review"]),
            text(&branch["ahead"]),
            text(&branch["behind"])
        );
        part.list.push(row(GROUP, &label, &detail));
    }
    part
}

/// A field as text. Anything missing or null is "unknown".
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => "unknown".into(),
    }
}

/// One row within Kajo's limits.
fn row(group: &str, label: &str, detail: &str) -> Row {
    Row {
        group: clip(group, plugin::GROUP_BYTES),
        label: marked(label, plugin::ROW_LABEL_BYTES, "[cut at 4 KiB]"),
        detail: marked(detail, plugin::DETAIL_BYTES, "[cut at 8 KiB]"),
        lanes: Vec::new(),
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
fn clip(text: &str, bytes: usize) -> String {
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
