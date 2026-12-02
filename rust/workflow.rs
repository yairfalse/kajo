//! The bundled Workflow plugin, run as `kajo-workflow`: who works in a
//! repository (`toimija sessions --json`), the proof of each branch (`sykli
//! status --json`), the accepted knowledge (`ohjaa brief --knowledge-only`)
//! and the recorded token usage (`vessa stats --period day`).
//!
//! Kajo registers it with the absolute path of each tool it finds, and only
//! the commands those tools can answer. Data a tool could not give is shown
//! as unknown, never as zero or none.

use crate::{
    plugin::{self, Context, Invocation, Manifest, OutputFormat, PluginCommand, Row, View},
    workbench::{capture, Keep, ToolView, Watch},
    Error, Result,
};
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub const ID: &str = "kajo.workflow";
/// The most of a tool's JSON report the plugin reads: twice what a view can
/// show, and a bound on what a noisy tool can make it hold.
const REPORT_LIMIT: usize = 2 * plugin::REPLY_LIMIT;
/// The executable, installed beside Kajo's own.
pub const EXECUTABLE: &str = "kajo-workflow";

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

    /// The command that reads this tool, with the deadline Kajo keeps.
    fn command(self) -> PluginCommand {
        let (id, label, context, seconds) = match self {
            Self::Toimija => ("sessions", "Toimija: Sessions", Context::Worktree, 20),
            Self::Sykli => ("proof", "Sykli: Proof Status", Context::Worktree, 20),
            Self::Ohjaa => ("briefing", "Ohjaa: Briefing", Context::Worktree, 10),
            Self::Vessa => ("usage", "Vessa: Token Usage", Context::None, 45),
        };
        PluginCommand {
            id: id.into(),
            label: label.into(),
            context,
            hidden: false,
            confirm: false,
            timeout_seconds: Some(seconds),
        }
    }
}

/// The tools the plugin reads, each by absolute path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tools(Vec<(Tool, PathBuf)>);

impl Tools {
    /// Each tool found on `PATH`, or where such tools are usually installed
    /// when Kajo starts with a short `PATH`: `~/.local/bin`, `~/.cargo/bin`,
    /// `/opt/homebrew/bin` and `/usr/local/bin`.
    pub fn installed() -> Self {
        let mut folders: Vec<PathBuf> = env::var_os("PATH")
            .map(|path| env::split_paths(&path).collect())
            .unwrap_or_default();
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            folders.extend([home.join(".local/bin"), home.join(".cargo/bin")]);
        }
        folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        Self::found_in(&folders)
    }

    /// Each tool's first executable file in `folders`, absolute folders only.
    pub fn found_in(folders: &[PathBuf]) -> Self {
        let executable = |path: &PathBuf| {
            fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        };
        Self(
            Tool::ALL
                .into_iter()
                .filter_map(|tool| {
                    folders
                        .iter()
                        .filter(|folder| folder.is_absolute())
                        .map(|folder| folder.join(tool.name()))
                        // The manifest passes paths as text.
                        .filter(|path| path.to_str().is_some())
                        .find(executable)
                        .map(|path| (tool, path))
                })
                .collect(),
        )
    }

    /// The tools as the manifest passes them: `--toimija PATH` and so on.
    pub fn from_arguments(arguments: &[String]) -> Result<Self> {
        let mut tools = Vec::new();
        let mut pairs = arguments.chunks(2);
        for pair in &mut pairs {
            let [flag, path] = pair else {
                return Err(Error::new(format!("{} needs a path.", pair[0])));
            };
            let tool = Tool::ALL
                .into_iter()
                .find(|tool| flag.strip_prefix("--") == Some(tool.name()))
                .ok_or_else(|| Error::new(format!("Unknown argument {flag}.")))?;
            if !path.starts_with('/') {
                return Err(Error::new(format!("{flag} needs an absolute path.")));
            }
            tools.push((tool, PathBuf::from(path)));
        }
        Ok(Self(tools))
    }

    fn arguments(&self) -> Vec<String> {
        self.0
            .iter()
            .flat_map(|(tool, path)| {
                [
                    format!("--{}", tool.name()),
                    path.to_string_lossy().into_owned(),
                ]
            })
            .collect()
    }

    fn path(&self, tool: Tool) -> Option<&Path> {
        self.0
            .iter()
            .find(|(found, _)| *found == tool)
            .map(|(_, path)| path.as_path())
    }
}

/// The registration for `executable` with the commands `tools` can answer,
/// or none when no tool is installed.
pub fn manifest(executable: &Path, tools: &Tools) -> Option<Manifest> {
    (!tools.0.is_empty()).then(|| Manifest {
        version: plugin::VERSION,
        id: ID.into(),
        label: "Workflow".into(),
        executable: executable.into(),
        arguments: tools.arguments(),
        output: OutputFormat::Json,
        commands: tools.0.iter().map(|(tool, _)| tool.command()).collect(),
    })
}

pub fn invoke(request: Invocation, tools: &Tools) -> Result<View> {
    let tool = Tool::ALL
        .into_iter()
        .find(|tool| tool.command().id == request.command)
        .ok_or_else(|| Error::new(format!("Unknown command {}.", request.command)))?;
    let executable = tools
        .path(tool)
        .ok_or_else(|| Error::new(format!("{} is not installed.", tool.name())))?;
    // Each tool runs in the plugin's process group, which Kajo stops as one
    // at the command's deadline or when its view closes, and a terminal on
    // Ctrl-C: the tool and whatever it started go with the plugin.
    if tool == Tool::Vessa {
        // Usage is recorded per user, not per checkout.
        let home = env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        return Ok(text_view(ToolView::Vessa.read(executable, &home)?));
    }
    let worktree = request
        .worktree
        .ok_or_else(|| Error::new("Run this from a tab in a Git worktree."))?;
    let worktree = Path::new(&worktree);
    let part = match tool {
        Tool::Toimija => sessions(executable, worktree),
        Tool::Sykli => proof(executable, worktree),
        _ => return Ok(text_view(ToolView::Ohjaa.read(executable, worktree)?)),
    };
    let text = format!("Worktree: {}", worktree.display());
    // Count the text as Kajo reads it: JSON, where a quote, a backslash or a
    // control character takes more bytes than in the path itself.
    let heading = serde_json::to_string(&text)?.len();
    Ok(View {
        title: tool.command().label,
        text,
        rows: fit(part, heading),
    })
}

fn text_view(view: crate::ViewData) -> View {
    View {
        title: view.title,
        text: view.text,
        rows: Vec::new(),
    }
}

/// What one tool said: status notices (unknown, partial coverage, none),
/// its warnings, and its list.
#[derive(Default)]
struct Part {
    status: Rows,
    warnings: Rows,
    list: Rows,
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
        }
    }
}

/// The rows that fit Kajo's limits: status notices first, then warnings,
/// then the list; the last rows count the warnings and other rows left out.
fn fit(part: Part, heading: usize) -> Vec<Row> {
    let Part {
        status,
        warnings,
        list,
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
    rows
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
    let mut notice = |label: &str, detail: &str| part.notice(GROUP, label, detail);
    // Exit 4 or a coverage other than "available": some sessions may be missing.
    let partial = code == Some(4) || report["coverage"]["status"] != "available";
    if partial {
        // Keep toimija's own reason and exit code; the plugin itself exits 0
        // for Kajo to show its view.
        let reason = report["coverage"]["reason"].as_str();
        let reason = reason.unwrap_or("toimija gave no reason");
        // Clip the reason, not the exit code, to fit the detail.
        let exit = format!(" (exit {})", exit(code));
        let reason = clip(reason, plugin::DETAIL_BYTES - exit.len());
        notice("Coverage is partial", &format!("{reason}{exit}"));
    }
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
            if report.code == Some(0) && report.json["schema"] == "sykli-branch-status.v1" =>
        {
            part.said(GROUP, "sykli", &report);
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
        label: clip(label, plugin::ROW_LABEL_BYTES),
        detail: clip(detail, plugin::DETAIL_BYTES),
        lanes: Vec::new(),
        actions: Vec::new(),
    }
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
