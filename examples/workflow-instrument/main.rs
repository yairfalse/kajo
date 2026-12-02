//! A Kajo instrument: who works in this repository (`toimija sessions --json`)
//! and the proof of each local branch (`sykli status --json`).
//! docs/instruments.md walks through building and running it.
//!
//! Kajo starts a worktree command in the checkout with a minimal PATH, so the
//! manifest passes each tool's absolute path as an argument:
//!   "arguments": ["--toimija", "/abs/path/toimija", "--sykli", "/abs/path/sykli"]
//! Data a tool could not give is shown as unknown, never as zero or none.

use serde_json::{json, Value};
use std::{env, io::Read, process::Command};

// Kajo refuses a view of more rows, or a reply of more bytes.
const ROW_LIMIT: usize = 1000;
const REPLY_LIMIT: usize = 1024 * 1024;
const DETAIL_LIMIT: usize = 8192;

fn main() {
    let reply = match run() {
        Ok(view) => json!({"version": 1, "view": view}),
        Err(message) => json!({"version": 1, "error": message}),
    };
    // An error is a reply too: exit 0 so Kajo shows the message.
    println!("{reply}");
}

fn run() -> Result<Value, String> {
    let mut request = String::new();
    std::io::stdin()
        .read_to_string(&mut request)
        .map_err(|error| format!("Could not read the request: {error}"))?;
    let request: Value = serde_json::from_str(&request)
        .map_err(|error| format!("The request is not JSON: {error}"))?;
    if request["command"] != "show" {
        return Err(format!("Unknown command {}.", request["command"]));
    }
    let worktree = request["worktree"]
        .as_str()
        .ok_or("Run this from a tab in a Git worktree.")?;
    let arguments: Vec<String> = env::args().skip(1).collect();
    let tool = |flag: &str| {
        arguments
            .iter()
            .position(|argument| argument == flag)
            .and_then(|index| arguments.get(index + 1))
            .filter(|path| path.starts_with('/'))
            .cloned()
            .ok_or(format!(
                "Add \"{flag}\" and an absolute path to the manifest's arguments."
            ))
    };
    let parts = [sessions(&tool("--toimija")?), proof(&tool("--sykli")?)];
    let text = format!("Worktree: {worktree}");
    // Count the text as Kajo reads it: JSON, where a quote, a backslash or a
    // control character takes more bytes than in the path itself.
    let heading = Value::from(text.as_str()).to_string().len();
    Ok(json!({"title": "Workflow", "text": text, "rows": fit(parts, heading)}))
}

/// What one tool said: status notices (unknown, partial coverage, none),
/// its warnings, and its list.
#[derive(Default)]
struct Part {
    status: Vec<Value>,
    warnings: Vec<Value>,
    list: Vec<Value>,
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
}

/// The rows that fit Kajo's limits. Every tool's status notices are kept
/// first, then warnings taken from each tool in turn, then list rows in
/// order; the last rows count the warnings and the other rows left out.
fn fit<const N: usize>(parts: [Part; N], heading: usize) -> Vec<Value> {
    const STATUS: usize = 0;
    const WARNING: usize = 1;
    const LIST: usize = 2;
    let mut order = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        order.extend(part.status.iter().map(|_| (index, STATUS)));
    }
    let most = parts
        .iter()
        .map(|part| part.warnings.len())
        .max()
        .unwrap_or(0);
    for turn in 0..most {
        for (index, part) in parts.iter().enumerate() {
            if turn < part.warnings.len() {
                order.push((index, WARNING));
            }
        }
    }
    for (index, part) in parts.iter().enumerate() {
        order.extend(part.list.iter().map(|_| (index, LIST)));
    }
    // Leave room for the title, the text and the two rows that count cuts.
    let mut used = heading + 1024;
    let mut kept = [[0usize; 3]; N];
    for (taken, &(index, kind)) in order.iter().enumerate() {
        let part = &parts[index];
        let rows = [&part.status, &part.warnings, &part.list][kind];
        used += rows[kept[index][kind]].to_string().len() + 1;
        if taken == ROW_LIMIT - 2 || used > REPLY_LIMIT {
            break;
        }
        kept[index][kind] += 1;
    }
    let (mut warnings_cut, mut rows_cut) = (0, 0);
    let mut rows = Vec::new();
    for (part, kept) in parts.into_iter().zip(kept) {
        warnings_cut += part.warnings.len() - kept[WARNING];
        rows_cut += part.status.len() - kept[STATUS] + part.list.len() - kept[LIST];
        rows.extend(part.status.into_iter().take(kept[STATUS]));
        rows.extend(part.warnings.into_iter().take(kept[WARNING]));
        rows.extend(part.list.into_iter().take(kept[LIST]));
    }
    if warnings_cut > 0 {
        let detail = format!("{warnings_cut} warnings not shown");
        rows.push(row("Kajo", "Warnings not shown", &detail));
    }
    if rows_cut > 0 {
        rows.push(row("Kajo", "More rows", &format!("{rows_cut} not shown")));
    }
    rows
}

/// Run a tool in the current directory, which is the worktree, and read its JSON.
/// Also gives what the tool said on stderr, to explain a failure.
fn tool_json(program: &str, args: &[&str]) -> Result<(Option<i32>, Value, String), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|error| format!("Could not run {program}: {error}"))?;
    let code = output.status.code();
    let said = said(&output.stderr);
    let value = serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("{program} printed no JSON (exit {code:?}){said}"))?;
    Ok((code, value, said))
}

/// Stderr as ": <text>", trimmed and at most 1 KiB, or nothing when empty.
fn said(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let mut kept = clip(text, 1024);
    if kept.len() < text.len() {
        kept.push('…');
    }
    format!(": {kept}")
}

fn sessions(toimija: &str) -> Part {
    const GROUP: &str = "Sessions · toimija";
    let mut part = Part::default();
    let mut notice = |label: &str, detail: &str| part.notice(GROUP, label, detail);
    let (code, report) = match tool_json(toimija, &["sessions", "--json"]) {
        Ok((code @ Some(0 | 4), report, _)) => (code, report),
        Ok((code, _, said)) => {
            notice("Unknown", &format!("toimija exited with {code:?}{said}"));
            return part;
        }
        Err(why) => {
            notice("Unknown", &why);
            return part;
        }
    };
    // Exit 4 or a coverage other than "available": some sessions may be missing.
    let partial = code == Some(4) || report["coverage"]["status"] != "available";
    if partial {
        // Keep toimija's own reason and exit code; the instrument itself must
        // exit 0 for Kajo to show its view.
        let reason = report["coverage"]["reason"].as_str();
        let reason = reason.unwrap_or("toimija gave no reason");
        let exit = code.map_or("unknown".into(), |code| code.to_string());
        // Clip the reason, not the exit code, to fit the detail.
        let exit = format!(" (exit {exit})");
        let reason = clip(reason, DETAIL_LIMIT - exit.len());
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

fn proof(sykli: &str) -> Part {
    const GROUP: &str = "Proof · sykli";
    let mut part = Part::default();
    let mut notice = |label: &str, detail: &str| part.notice(GROUP, label, detail);
    let report = match tool_json(sykli, &["status", "--json"]) {
        Ok((Some(0), report, _)) if report["schema"] == "sykli-branch-status.v1" => report,
        Ok((code, report, said)) => {
            let schema = &report["schema"];
            notice(
                "Unknown",
                &format!("sykli exited with {code:?}, schema {schema}{said}"),
            );
            return part;
        }
        Err(why) => {
            notice("Unknown", &why);
            return part;
        }
    };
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

/// One row within Kajo's limits: group 160, label 4096, detail 8192 bytes.
fn row(group: &str, label: &str, detail: &str) -> Value {
    json!({"group": clip(group, 160), "label": clip(label, 4096), "detail": clip(detail, DETAIL_LIMIT)})
}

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
