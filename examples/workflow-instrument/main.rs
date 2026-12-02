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
    let mut rows = Vec::new();
    sessions(&tool("--toimija")?, &mut rows);
    proof(&tool("--sykli")?, &mut rows);
    let text = format!("Worktree: {worktree}");
    // Keep the rows that fit both limits, with room for the title, the text
    // and a last row that says how many were left out.
    let mut used = text.len() + 1024;
    let mut kept = 0;
    for row in &rows {
        used += row.to_string().len() + 1;
        if kept == ROW_LIMIT || used > REPLY_LIMIT {
            break;
        }
        kept += 1;
    }
    if kept < rows.len() {
        kept = kept.min(ROW_LIMIT - 1);
        let hidden = rows.len() - kept;
        rows.truncate(kept);
        rows.push(row("Kajo", "More rows", &format!("{hidden} not shown")));
    }
    Ok(json!({"title": "Workflow", "text": text, "rows": rows}))
}

/// Run a tool in the current directory, which is the worktree, and read its JSON.
fn tool_json(program: &str, args: &[&str]) -> Result<(Option<i32>, Value), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|error| format!("Could not run {program}: {error}"))?;
    let code = output.status.code();
    let value = serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("{program} printed no JSON (exit {code:?})"))?;
    Ok((code, value))
}

fn sessions(toimija: &str, rows: &mut Vec<Value>) {
    const GROUP: &str = "Sessions · toimija";
    let (code, report) = match tool_json(toimija, &["sessions", "--json"]) {
        Ok((code @ Some(0 | 4), report)) => (code, report),
        Ok((code, _)) => {
            return rows.push(row(
                GROUP,
                "Unknown",
                &format!("toimija exited with {code:?}"),
            ))
        }
        Err(why) => return rows.push(row(GROUP, "Unknown", &why)),
    };
    // Exit 4 or a coverage other than "available": some sessions may be missing.
    let partial = code == Some(4) || report["coverage"]["status"] != "available";
    if partial {
        // Keep toimija's own reason and exit code; the instrument itself must
        // exit 0 for Kajo to show its view.
        let reason = report["coverage"]["reason"].as_str();
        let reason = reason.unwrap_or("toimija gave no reason");
        let exit = code.map_or("unknown".into(), |code| code.to_string());
        let detail = format!("{reason} (exit {exit})");
        rows.push(row(GROUP, "Coverage is partial", &detail));
    }
    for warning in report["warnings"].as_array().into_iter().flatten() {
        rows.push(row(GROUP, "Warning", &text(&warning["message"])));
    }
    // Without its lists the report says nothing about who is working.
    // `elsewhere` is left out when empty.
    let listed = report["sessions"].as_array();
    let elsewhere = match &report["elsewhere"] {
        Value::Null => Some(&[][..]),
        value => value.as_array().map(Vec::as_slice),
    };
    let (Some(listed), Some(elsewhere)) = (listed, elsewhere) else {
        let why = "toimija's report has no list of sessions";
        return rows.push(row(GROUP, "Unknown", why));
    };
    // This worktree's sessions, then those in the clone's other worktrees or
    // started outside any repository with this one in scope.
    let before = rows.len();
    for session in listed.iter().chain(elsewhere) {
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
        rows.push(row(GROUP, &label, &detail));
    }
    if rows.len() == before && !partial {
        rows.push(row(
            GROUP,
            "No sessions",
            "toimija lists none for this repository",
        ));
    }
}

fn proof(sykli: &str, rows: &mut Vec<Value>) {
    const GROUP: &str = "Proof · sykli";
    let report = match tool_json(sykli, &["status", "--json"]) {
        Ok((Some(0), report)) if report["schema"] == "sykli-branch-status.v1" => report,
        Ok((code, report)) => {
            let detail = format!("sykli exited with {code:?}, schema {}", report["schema"]);
            return rows.push(row(GROUP, "Unknown", &detail));
        }
        Err(why) => return rows.push(row(GROUP, "Unknown", &why)),
    };
    for warning in report["warnings"].as_array().into_iter().flatten() {
        rows.push(row(GROUP, "Warning", &text(warning)));
    }
    let Some(branches) = report["branches"].as_array() else {
        let why = "sykli's report has no list of branches";
        return rows.push(row(GROUP, "Unknown", why));
    };
    for branch in branches {
        let current = if branch["current"] == true {
            " (checked out)"
        } else {
            ""
        };
        let detail = format!(
            "proof {} · review {} · {} ahead, {} behind",
            text(&branch["proof"]),
            text(&branch["review"]),
            text(&branch["ahead"]),
            text(&branch["behind"])
        );
        rows.push(row(
            GROUP,
            &format!("{}{current}", text(&branch["branch"])),
            &detail,
        ));
    }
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
    json!({"group": clip(group, 160), "label": clip(label, 4096), "detail": clip(detail, 8192)})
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
