//! The Workflow plugin's fuller views: Sykli's marks and kept review
//! findings, Ohjaa's knowledge, and Vessa's digest. Each reads its tool's
//! own report and shows it in the plugin standard's rows and marks: what a
//! tool could not give is unknown, never none or zero, and a tool's own
//! word that it saw only part (exit 4, warnings) makes the view partial.

use crate::{
    plugin::{self, Action, Mark, Row, Tone, View},
    workbench::{capture, Keep, Watch},
    workflow::{clip, exit, mark, row, said, text, tool_json},
    Error, Result,
};
use serde_json::{json, Value};
use std::path::Path;

/// Where Sykli keeps its reviews, one note per tree (`sykli-review.v1`).
const REVIEW_NOTES: &str = "refs/notes/sykli/review";

/// A full object ID: 40 or 64 hexadecimal digits.
fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn short(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

/// The bytes of a reply kept for a view's title, text and partial note.
const VIEW_ROOM: usize = 64 * 1024;

/// Keep the rows one view can hold, by count and by the bytes of one reply,
/// and say how many were left out.
fn cut_rows(rows: &mut Vec<Row>) -> Option<String> {
    let mut used = 0;
    let mut keep = rows.len().min(plugin::ROW_LIMIT);
    for (index, row) in rows.iter().enumerate().take(keep) {
        used += serde_json::to_vec(row).map_or(plugin::REPLY_LIMIT, |bytes| bytes.len()) + 1;
        if used > plugin::REPLY_LIMIT - VIEW_ROOM {
            keep = index;
            break;
        }
    }
    let cut = rows.len() - keep;
    rows.truncate(keep);
    (cut > 0).then(|| format!("{cut} rows did not fit in one view and are not shown"))
}

// --- Sykli -----------------------------------------------------------------

/// What `sykli status` says of a branch's proof, as a mark.
fn sykli_proof(proof: &Value) -> Mark {
    match proof.as_str() {
        Some("proven") => mark("proven", Tone::Good),
        Some("failed") => mark("proof failed", Tone::Bad),
        Some("none") => mark("not proven", Tone::Warn),
        Some("conflict") => mark("proof conflict", Tone::Bad),
        Some("pending") => mark("proof pending", Tone::Quiet),
        _ => mark("proof unknown", Tone::Quiet),
    }
}

/// What `sykli status` says of a branch's review, as a mark.
fn sykli_review(review: &Value) -> Mark {
    match review.as_str() {
        Some("fine") => mark("review fine", Tone::Good),
        Some("look") => mark("review: look", Tone::Warn),
        Some("blocking") => mark("blocking", Tone::Bad),
        Some("overruled") => mark("overruled", Tone::Quiet),
        Some("stale") => mark("review stale", Tone::Warn),
        Some("no-evidence") => mark("review without evidence", Tone::Warn),
        Some("none") => mark("no review", Tone::Quiet),
        Some("-") => mark("nothing to review", Tone::Quiet),
        _ => mark("review unknown", Tone::Quiet),
    }
}

/// What `sykli status` says of a person's approval (`land.approval`; its
/// `land.person` lists the path patterns that ask for one), where it says
/// anything worth a mark.
fn sykli_person(land: &Value) -> Option<Mark> {
    match land["approval"].as_str()? {
        "needed" => Some(mark("needs you", Tone::Warn)),
        "stale" => Some(mark("approve again", Tone::Warn)),
        "approved" => Some(mark("approved", Tone::Good)),
        "behind" => Some(mark("behind its base", Tone::Warn)),
        "unreadable" | "unknown" => Some(mark("approval unknown", Tone::Quiet)),
        _ => None,
    }
}

/// The marks and actions of one branch of `sykli status --json`: `checked
/// out` where it is, its proof, review and approval, and
/// its commit's proof and kept review findings.
pub(crate) fn sykli_branch(item: &mut Row, branch: &Value) {
    let name = text(&branch["branch"]);
    item.marks = Vec::new();
    if branch["current"] == true {
        item.marks.push(mark("checked out", Tone::Accent));
    }
    item.marks.push(sykli_proof(&branch["proof"]));
    item.marks.push(sykli_review(&branch["review"]));
    item.marks.extend(sykli_person(&branch["land"]));
    if let Some(commit) = branch["commit"].as_str().filter(|id| object_id(id)) {
        item.actions.push(Action {
            command: "commit-proof".into(),
            label: "Proof for This Commit".into(),
            input: Value::from(commit),
        });
    }
    if let Some(tree) = branch["tree"].as_str().filter(|id| object_id(id)) {
        item.actions.push(Action {
            command: "review-findings".into(),
            label: "Review Findings".into(),
            input: json!({"tree": tree, "branch": name}),
        });
    }
}

/// The review Sykli keeps for a tree, from its note, by severity: what
/// blocks first, then what to look at, with who reviewed, against what,
/// the round it followed, and a person's overrule.
pub(crate) fn review_findings(git: &Path, worktree: &Path, input: &Value) -> Result<View> {
    let tree = input["tree"].as_str().unwrap_or_default();
    if !object_id(tree) {
        return Err(Error::new("The review's tree is not a tree ID."));
    }
    let branch = clip(&text(&input["branch"]), 200);
    let title = "Sykli: Review Findings".to_string();
    let mut summary = format!("Branch: {branch} · tree {}\n", short(tree));
    let unknown = |why: String| View {
        title: title.clone(),
        text: format!("Branch: {branch} · tree {}", short(tree)),
        rows: vec![row("Review", "Unknown", &why)],
        partial: Some(clip(&why, plugin::PARTIAL_BYTES)),
        compact: true,
        focus: None,
    };
    let output = match capture(
        git,
        &["notes", "--ref", REVIEW_NOTES, "show", tree],
        worktree,
        Keep::First,
        plugin::REPLY_LIMIT,
        Watch::Caller,
    ) {
        Ok(output) => output,
        Err(error) => return Ok(unknown(format!("Could not run git: {error}"))),
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.code == Some(1) && stderr.to_ascii_lowercase().contains("no note found") {
        summary.push_str("No review is kept for this tree.");
        return Ok(View {
            title,
            text: summary,
            compact: true,
            ..View::default()
        });
    }
    if output.code != Some(0) || output.truncated {
        return Ok(unknown(format!(
            "git notes exited with {}{}",
            exit(output.code),
            said(&stderr)
        )));
    }
    let note: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    if note["schema"] != "sykli-review.v1" || !note["findings"].is_array() {
        return Ok(unknown(
            "the note on this tree is not a review sykli wrote (sykli-review.v1)".into(),
        ));
    }
    summary.push_str(&format!(
        "{branch} · {} · by {} · against {}",
        text(&note["level"]),
        text(&note["reviewer"]),
        short(&text(&note["base"]))
    ));
    if let Some(follows) = note["follows"].as_str() {
        summary.push_str(&format!(" · follows {}", short(follows)));
    }
    if note["overruled"].is_object() {
        summary.push_str(&format!(
            " · overruled by a person: {}",
            text(&note["overruled"]["why"])
        ));
    }
    let findings = note["findings"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut rows = Vec::new();
    for (wanted, group, word, tone) in [
        ("blocking", "Blocking", "blocking", Tone::Bad),
        ("look", "To look at", "look", Tone::Warn),
    ] {
        for finding in findings.iter().filter(|finding| finding["level"] == wanted) {
            let mut item = row(group, &text(&finding["text"]), "");
            item.marks = vec![mark(word, tone)];
            rows.push(item);
        }
    }
    let partial = cut_rows(&mut rows);
    Ok(View {
        title,
        text: summary,
        rows,
        partial,
        compact: true,
        ..View::default()
    })
}

// --- Ohjaa -----------------------------------------------------------------

/// A tool's plain text report: its stdout, exit code and stderr.
fn tool_text(
    executable: &Path,
    args: &[&str],
    directory: &Path,
) -> std::result::Result<(String, Option<i32>, String, bool), String> {
    let output = capture(
        executable,
        args,
        directory,
        Keep::First,
        plugin::REPLY_LIMIT,
        Watch::Caller,
    )
    .map_err(|error| error.to_string())?;
    Ok((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.code,
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.truncated,
    ))
}

/// The items of `ohjaa review --list`, as Ohjaa prints them: each item's
/// label on a line of its own, its body, reasons and changes indented under
/// it (joined as the detail), and a closing count, which is left out.
fn waiting_items(list: &str) -> Vec<(String, String)> {
    let mut items: Vec<(String, Vec<String>)> = Vec::new();
    for line in list.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            if let Some((_, detail)) = items.last_mut() {
                detail.push(line.trim().to_string());
            }
            continue;
        }
        let closing = line.starts_with("nothing is waiting")
            || line.starts_with("No readable proposals")
            || line.contains(" waiting; decide with `ohjaa review`");
        if !closing {
            items.push((line.trim().to_string(), Vec::new()));
        }
    }
    items
        .into_iter()
        .map(|(label, detail)| (label, detail.join(" · ")))
        .collect()
}

/// One node of `ohjaa list`: scope, status, kind, id, as-of date and text,
/// in its columns. None when the line is not such a row.
fn knowledge_node(line: &str) -> Option<[&str; 6]> {
    let mut rest = line;
    let mut fields = [""; 6];
    for field in fields.iter_mut().take(5) {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        *field = &rest[..end];
        rest = &rest[end..];
    }
    fields[5] = rest.trim();
    let date = fields[4].as_bytes();
    let dated = date.len() == 10
        && date[4] == b'-'
        && date[7] == b'-'
        && date
            .iter()
            .enumerate()
            .all(|(at, byte)| at == 4 || at == 7 || byte.is_ascii_digit());
    let kinds = ["decision", "fact", "taste", "lesson"];
    (dated && kinds.contains(&fields[2]) && !fields[5].is_empty()).then_some(fields)
}

/// The knowledge Ohjaa holds for this worktree, grouped by kind, and what
/// waits for a person's decision first. A line Kajo cannot read is shown as
/// it is, and makes the view partial.
pub(crate) fn knowledge(ohjaa: &Path, worktree: &Path) -> View {
    let title = "Ohjaa: Knowledge".to_string();
    let heading = format!("Worktree: {}", worktree.display());
    let (mut listed, code, stderr, listed_cut) = match tool_text(ohjaa, &["list"], worktree) {
        Ok(listed) => listed,
        Err(error) => {
            let why = format!("Could not run ohjaa: {error}");
            return View {
                title,
                text: heading,
                rows: vec![row("Knowledge", "Unknown", &why)],
                partial: Some(why),
                compact: true,
                focus: None,
            };
        }
    };
    if !matches!(code, Some(0 | 4)) {
        let why = format!("ohjaa exited with {}{}", exit(code), said(&stderr));
        return View {
            title,
            text: heading,
            rows: vec![row("Knowledge", "Unknown", &why)],
            partial: Some(clip(&why, plugin::PARTIAL_BYTES)),
            compact: true,
            focus: None,
        };
    }
    let mut partial = Vec::new();
    let mut rows = Vec::new();
    // What waits for a person comes first.
    // How many proposals wait: unknown until Ohjaa says, and a lower bound
    // when it could read only some of them.
    let mut waiting = Some(0);
    let mut waiting_in_part = false;
    match tool_text(ohjaa, &["review", "--list"], worktree) {
        Ok((list, code @ Some(0 | 4), stderr, cut)) => {
            waiting_in_part = code == Some(4) || cut;
            if cut {
                partial.push("ohjaa printed more about what waits than Kajo reads (1 MiB).".into());
            }
            for (label, detail) in waiting_items(&list) {
                let mut item = row("Waiting for you", &label, &detail);
                item.marks = vec![mark("waiting", Tone::Warn)];
                rows.push(item);
                waiting = waiting.map(|count| count + 1);
            }
            // Exit 4: some proposals could not be read; the rest are kept.
            if code == Some(4) {
                partial.push(format!(
                    "ohjaa could read only part of what waits (exit 4){}",
                    said(&stderr)
                ));
            }
        }
        Ok((_, code, stderr, _)) => {
            let why = format!(
                "ohjaa review --list exited with {}{}",
                exit(code),
                said(&stderr)
            );
            rows.push(row("Waiting for you", "Unknown", &why));
            partial.push(why);
            waiting = None;
        }
        Err(error) => {
            let why = format!("Could not ask ohjaa what waits: {error}");
            rows.push(row("Waiting for you", "Unknown", &why));
            partial.push(why);
            waiting = None;
        }
    }
    if listed_cut {
        // The last line may be cut in two: leave it out, and say so.
        if let Some(end) = listed.rfind('\n') {
            listed.truncate(end);
        }
        partial.push("ohjaa printed more than Kajo reads (1 MiB); the rest is not shown.".into());
    }
    let (mut current, mut unread) = (0, Vec::new());
    let mut by_kind: Vec<(&str, Vec<Row>)> = ["Decisions", "Facts", "Tastes", "Lessons"]
        .into_iter()
        .map(|group| (group, Vec::new()))
        .collect();
    for line in listed.lines().filter(|line| !line.trim().is_empty()) {
        let Some([scope, status, kind, id, date, body]) = knowledge_node(line) else {
            unread.push(line.trim());
            continue;
        };
        let at = ["decision", "fact", "taste", "lesson"]
            .iter()
            .position(|known| *known == kind)
            .unwrap_or(0);
        let mut item = row(by_kind[at].0, id, body);
        item.marks = vec![
            mark(scope, Tone::Quiet),
            mark(&format!("as of {date}"), Tone::Quiet),
        ];
        if status == "current" {
            current += 1;
        } else {
            item.marks.push(mark(status, Tone::Quiet));
        }
        by_kind[at].1.push(item);
    }
    rows.extend(by_kind.into_iter().flat_map(|(_, rows)| rows));
    for line in &unread {
        rows.push(row("Not read", line, ""));
    }
    if !unread.is_empty() {
        let lines = if unread.len() == 1 { "1 line" } else { "lines" };
        let count = if unread.len() == 1 {
            String::new()
        } else {
            format!("{} ", unread.len())
        };
        partial.push(format!(
            "ohjaa list printed {count}{lines} Kajo could not read; {} shown as {} {}.",
            if unread.len() == 1 {
                "it is"
            } else {
                "they are"
            },
            if unread.len() == 1 { "it" } else { "they" },
            if unread.len() == 1 { "is" } else { "are" }
        ));
    }
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        rows.push(row("ohjaa said", "ohjaa said", line));
    }
    if code == Some(4) {
        partial.insert(
            0,
            "ohjaa could list only part of the knowledge (exit 4); what it said is shown.".into(),
        );
    }
    if let Some(note) = cut_rows(&mut rows) {
        partial.push(note);
    }
    let nodes = if current == 1 { "node" } else { "nodes" };
    View {
        title,
        text: format!(
            "{heading}\n{current} current {nodes} · {}",
            waiting.map_or_else(
                || "what waits for you is unknown".to_string(),
                |waiting| if waiting_in_part {
                    format!("at least {waiting} waiting for you; more could not be read")
                } else if waiting == 0 {
                    "nothing waiting for you".to_string()
                } else {
                    format!("{waiting} waiting for you")
                }
            )
        ),
        rows,
        partial: (!partial.is_empty()).then(|| clip(&partial.join(" "), plugin::PARTIAL_BYTES)),
        compact: true,
        focus: None,
    }
}

// --- Vessa -----------------------------------------------------------------

/// A UTC time as people read it: `2026-12-03 01:00 UTC`. Anything else,
/// another offset included, is shown as it is.
fn when(value: &Value) -> String {
    let time = text(value);
    let utc = time.ends_with('Z') || time.ends_with("+00:00");
    match (time.get(..10), time.get(11..16)) {
        (Some(date), Some(clock)) if utc && time.as_bytes().get(10) == Some(&b'T') => {
            format!("{date} {clock} UTC")
        }
        _ => time,
    }
}

/// A snapshot's age in words: seconds, minutes, hours and minutes, or days
/// and hours.
fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        3600..86_400 => {
            let minutes = seconds % 3600 / 60;
            if minutes == 0 {
                format!("{} h", seconds / 3600)
            } else {
                format!("{} h {minutes} min", seconds / 3600)
            }
        }
        _ => format!("{} d {} h", seconds / 86_400, seconds % 86_400 / 3600),
    }
}

/// `count` of `one`, in words: `1 subagent`, `2 subagents`.
fn counted(count: &Value, one: &str, many: &str) -> String {
    match count.as_u64() {
        Some(1) => format!("1 {one}"),
        Some(count) => format!("{count} {many}"),
        None => format!("{many} unknown"),
    }
}

/// The tokens Vessa measured, each named; a missing count is unknown.
fn tokens(entry: &Value) -> String {
    let field = |name: &str| text(&entry[format!("{name}_tokens")]);
    format!(
        "input {} · output {} · cache read {} · cache write {} (measured by vessa)",
        field("input"),
        field("output"),
        field("cache_read"),
        field("cache_write")
    )
}

/// What Vessa's last digest snapshot holds: who is live, the open pull
/// requests, the repositories, each session with its measured tokens, and
/// the totals by agent. Kajo never refreshes the snapshot (that asks
/// GitHub); it says how old it is.
pub(crate) fn digest(vessa: &Path, home: &Path) -> View {
    let title = "Vessa: Digest".to_string();
    let unknown = |why: String| View {
        title: title.clone(),
        text: String::new(),
        rows: vec![row("Digest", "Unknown", &why)],
        partial: Some(clip(&why, plugin::PARTIAL_BYTES)),
        compact: true,
        focus: None,
    };
    let report = match tool_json("vessa", vessa, &["digest", "--json", "--no-collect"], home) {
        Ok(report)
            if matches!(report.code, Some(0 | 4)) && report.json["schema"] == "vessa-digest.v1" =>
        {
            report
        }
        Ok(report) => {
            let schema = &report.json["schema"];
            return unknown(format!(
                "vessa exited with {}, schema {schema}{}",
                exit(report.code),
                said(&report.stderr)
            ));
        }
        Err(why) => return unknown(why),
    };
    let digest = &report.json;
    let mut partial: Vec<String> = digest["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(text)
        .collect();
    if report.code == Some(4) {
        partial.insert(0, "vessa could read only part (exit 4)".into());
    }
    match digest["unplaced"].as_u64() {
        Some(0) => {}
        Some(count) => partial.push(format!("{count} sessions vessa could not place")),
        None => partial.push("how many sessions vessa could not place is unknown".into()),
    }
    if !digest["now"]["warning"].is_null() {
        partial.push(text(&digest["now"]["warning"]));
    }
    if !digest["collect_unfinished"].is_null() {
        partial.push("vessa's last collect did not finish".into());
    }
    if digest["now"]["more"] == true {
        let shown = digest["now"]["pull_requests"]
            .as_array()
            .map_or(0, Vec::len);
        partial.push(format!(
            "vessa lists the first {shown} of {} open pull requests",
            text(&digest["now"]["total"])
        ));
    }
    let mut rows = Vec::new();
    let mut section = |name: &str, list: &Value, partial: &mut Vec<String>| -> Vec<Value> {
        match list.as_array() {
            Some(list) => list.clone(),
            None => {
                let why = format!("vessa's digest has no list of {}", name.to_lowercase());
                rows.push(row(name, "Unknown", &why));
                partial.push(why);
                Vec::new()
            }
        }
    };
    let live = section("Live now", &digest["live"], &mut partial);
    let pulls = section(
        "Open pull requests",
        &digest["now"]["pull_requests"],
        &mut partial,
    );
    let repos = section("Repositories", &digest["repos"], &mut partial);
    let sessions = section("Sessions", &digest["sessions"], &mut partial);
    let agents = section("By agent", &digest["by_agent"], &mut partial);
    for entry in &live {
        rows.push(row("Live now", &text(entry), ""));
    }
    for pull in &pulls {
        let mut item = row(
            "Open pull requests",
            &text(&pull["title"]),
            &format!(
                "{} · updated {} · {}",
                text(&pull["author"]),
                when(&pull["updated_at"]),
                text(&pull["url"])
            ),
        );
        item.marks = vec![
            mark(&text(&pull["repository"]), Tone::Plain),
            mark(&format!("#{}", text(&pull["number"])), Tone::Accent),
        ];
        if pull["draft"] == true {
            item.marks.push(mark("draft", Tone::Quiet));
        }
        rows.push(item);
    }
    for repo in &repos {
        let mut detail = text(&repo["root"]);
        for note in ["reason", "warning"] {
            if repo[note].as_str().is_some_and(|value| !value.is_empty()) {
                detail.push_str(&format!(" · {}", text(&repo[note])));
            }
        }
        let mut item = row("Repositories", &text(&repo["name"]), &detail);
        item.marks = vec![mark(&text(&repo["branch"]), Tone::Accent)];
        item.marks.push(match repo["proof"].as_str() {
            Some("passed") => mark("proven", Tone::Good),
            Some("failed") => mark("proof failed", Tone::Bad),
            _ => mark(&format!("proof {}", text(&repo["proof"])), Tone::Quiet),
        });
        match repo["ahead"].as_u64() {
            Some(0) => {}
            Some(ahead) => item
                .marks
                .push(mark(&format!("{ahead} ahead"), Tone::Quiet)),
            None => item.marks.push(mark("ahead unknown", Tone::Quiet)),
        }
        match repo["behind"].as_u64() {
            Some(0) => {}
            Some(behind) => item
                .marks
                .push(mark(&format!("{behind} behind"), Tone::Warn)),
            None => item.marks.push(mark("behind unknown", Tone::Quiet)),
        }
        rows.push(item);
    }
    for session in &sessions {
        let folder = text(&session["cwd"]);
        let folder = Path::new(&folder)
            .file_name()
            .map_or(folder.clone(), |name| name.to_string_lossy().into_owned());
        let agent = text(&session["agent"]);
        let mut item = row(
            "Sessions",
            &format!("{agent} · {folder}"),
            &format!(
                "started {} · last {} · {}",
                when(&session["started_at"]),
                when(&session["last_at"]),
                tokens(session)
            ),
        );
        item.marks = vec![mark(&agent, Tone::Accent)];
        if session["subagents"].as_u64() != Some(0) {
            item.marks.push(mark(
                &counted(&session["subagents"], "subagent", "subagents"),
                Tone::Quiet,
            ));
        }
        if session["limitations"].as_u64() != Some(0) {
            item.marks.push(mark(
                &counted(&session["limitations"], "limitation", "limitations"),
                Tone::Warn,
            ));
        }
        rows.push(item);
    }
    for agent in &agents {
        let mut item = row("By agent", &text(&agent["agent"]), &tokens(agent));
        item.marks = vec![mark(
            &counted(&agent["sessions"], "session", "sessions"),
            Tone::Quiet,
        )];
        rows.push(item);
    }
    if let Some(note) = cut_rows(&mut rows) {
        partial.push(note);
    }
    let snapshot = digest["snapshot_age_seconds"].as_u64().map_or_else(
        || "of unknown age".to_string(),
        |seconds| format!("{} old", age(seconds)),
    );
    let text = format!(
        "Since {} · snapshot {snapshot}\nKajo reads vessa's last snapshot and never asks GitHub: run `vessa digest` in a shell to refresh it.",
        text(&digest["since"])
    );
    View {
        title,
        text,
        rows,
        partial: (!partial.is_empty()).then(|| {
            clip(
                &format!("vessa could not read everything: {}", partial.join("; ")),
                plugin::PARTIAL_BYTES,
            )
        }),
        compact: true,
        focus: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ohjaa_row_is_read_by_its_columns_or_not_at_all() {
        let line =
            "repo     current    decision  build-small   2026-12-01  Build the smallest thing.";
        assert_eq!(
            knowledge_node(line),
            Some([
                "repo",
                "current",
                "decision",
                "build-small",
                "2026-12-01",
                "Build the smallest thing."
            ])
        );
        for line in [
            "a line the table does not hold",
            "repo current note x 2026-12-01 text",
            "repo current decision x 12/01/2026 text",
            "repo current decision x 2026-12-01",
        ] {
            assert_eq!(knowledge_node(line), None, "{line}");
        }
    }

    #[test]
    fn waiting_items_are_read_as_ohjaa_prints_them() {
        let list = "\none-id  [decision · mine]\n    The body.\n    why: a reason\n\ntwo-id  [fact · repo · kajo]\n    Another.\n\n2 waiting; decide with `ohjaa review` at a terminal\n";
        assert_eq!(
            waiting_items(list),
            [
                (
                    "one-id  [decision · mine]".to_string(),
                    "The body. · why: a reason".to_string()
                ),
                (
                    "two-id  [fact · repo · kajo]".to_string(),
                    "Another.".to_string()
                ),
            ]
        );
        assert!(waiting_items("nothing is waiting for a decision\n").is_empty());
    }

    #[test]
    fn rows_past_one_reply_s_bytes_are_cut_and_counted() {
        // 200 rows of 8 KiB details: well under 1000 rows, over 1 MiB.
        let detail = "d".repeat(plugin::DETAIL_BYTES - 100);
        let mut rows: Vec<Row> = (0..200).map(|_| row("g", "l", &detail)).collect();
        let note = cut_rows(&mut rows).expect("cut");
        let bytes: usize = rows
            .iter()
            .map(|row| serde_json::to_vec(row).unwrap().len() + 1)
            .sum();
        assert!(bytes <= plugin::REPLY_LIMIT - VIEW_ROOM, "{bytes}");
        assert_eq!(
            note,
            format!(
                "{} rows did not fit in one view and are not shown",
                200 - rows.len()
            )
        );
    }

    #[test]
    fn rows_past_one_view_are_cut_and_counted() {
        let mut rows: Vec<Row> = (0..plugin::ROW_LIMIT + 5)
            .map(|_| row("g", "l", ""))
            .collect();
        assert_eq!(
            cut_rows(&mut rows).as_deref(),
            Some("5 rows did not fit in one view and are not shown")
        );
        assert_eq!(rows.len(), plugin::ROW_LIMIT);
        assert_eq!(cut_rows(&mut rows), None);
    }

    #[test]
    fn a_snapshots_age_reads_in_the_largest_units_that_matter() {
        assert_eq!(age(42), "42 s");
        assert_eq!(age(600), "10 min");
        assert_eq!(age(3600), "1 h");
        assert_eq!(age(5400), "1 h 30 min");
        assert_eq!(age(90_000), "1 d 1 h");
    }
}
