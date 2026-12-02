use crate::{
    inspect,
    plugin::{self, Action, Context, Invocation, Manifest, PluginCommand, Row, View},
    process, resolve_worktree, Error, Request, Result, Selection,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};

const PATH_LIMIT: usize = 230;
const HISTORY_LIMIT: usize = 80;
const PATCH_LIMIT: usize = 384 * 1024;

pub(crate) fn manifest(executable: &Path) -> Manifest {
    Manifest {
        version: plugin::VERSION,
        id: "kajo.git".into(),
        label: "Git".into(),
        executable: executable.into(),
        arguments: vec![],
        output: plugin::OutputFormat::Json,
        commands: [
            (
                "review",
                "Git: Review Worktree",
                Context::Worktree,
                false,
                false,
            ),
            ("history", "Git: History", Context::Worktree, false, false),
            (
                "inspect-selection",
                "Git: Inspect Selected Commit",
                Context::WorktreeSelection,
                false,
                false,
            ),
            ("diff", "Review Diff", Context::Worktree, true, false),
            ("commit", "Inspect Commit", Context::Worktree, true, false),
            ("stage", "Stage File", Context::Worktree, true, true),
            ("unstage", "Unstage File", Context::Worktree, true, true),
            ("preview", "Preview File", Context::Worktree, true, false),
        ]
        .into_iter()
        .map(|(id, label, context, hidden, confirm)| PluginCommand {
            id: id.into(),
            label: label.into(),
            context,
            hidden,
            confirm,
            timeout_seconds: None,
        })
        .collect(),
    }
}

pub fn invoke(request: Invocation) -> Result<View> {
    if request.version != plugin::VERSION {
        return Err(Error::new("Unsupported Git plugin protocol."));
    }
    let root = PathBuf::from(resolve_worktree(Path::new(
        request
            .worktree
            .as_deref()
            .ok_or_else(|| Error::new("Choose a worktree."))?,
    ))?);
    match request.command.as_str() {
        "review" => review(&root),
        "history" => history(&root),
        "inspect-selection" | "commit" => commit(&root, string(&request.input)?),
        "diff" => diff(&root, serde_json::from_value(request.input)?),
        "stage" | "unstage" => index(
            &root,
            serde_json::from_value(request.input)?,
            request.command == "stage",
        ),
        "preview" => {
            let path = string(&request.input)?;
            path_arg(path)?;
            let parsed = crate::workbench::preview_path(&root.join(path), Some(&root))?;
            Ok(View {
                title: "File Preview".into(),
                text: format!("{}\n\n{}", parsed.title, parsed.text),
                rows: vec![],
            })
        }
        _ => Err(Error::new("Unknown Git command.")),
    }
}

fn string(input: &Value) -> Result<&str> {
    input
        .as_str()
        .ok_or_else(|| Error::new("Expected a text selection."))
}

fn git(root: &Path, args: &[&str], limit: usize) -> Result<process::Output> {
    process::run(
        crate::core::git_command(root)?.args(args),
        &[],
        limit,
        Duration::from_secs(4),
        None,
        false,
    )
}

fn complete(output: process::Output) -> Result<Vec<u8>> {
    if output.truncated {
        return Err(Error::new(
            "Git output exceeded the limit; no partial records were used.",
        ));
    }
    if !output.status.success() {
        return Err(git_error(&output));
    }
    Ok(output.stdout)
}

fn git_error(output: &process::Output) -> Error {
    Error::new(format!(
        "Git exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

pub(crate) fn no_external_filters(root: &Path) -> Result<()> {
    let output = git(
        root,
        &["config", "--get-regexp", r"^filter\..*\.(clean|process)$"],
        8192,
    )?;
    if output.truncated || output.status.success() {
        return Err(Error::new("This checkout configures external Git filters. Use its terminal to review or stage working files."));
    }
    if output.status.code() != Some(1) || !output.stderr.is_empty() {
        return Err(git_error(&output));
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Staged,
    Unstaged,
    Untracked,
    Conflicted,
}
impl Side {
    fn label(self) -> &'static str {
        match self {
            Self::Staged => "Staged",
            Self::Unstaged => "Unstaged",
            Self::Untracked => "Untracked",
            Self::Conflicted => "Conflicted",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    side: Side,
    path: String,
    original: Option<String>,
    head: String,
}

struct Status {
    branch: String,
    head: String,
    files: Vec<Entry>,
    clipped: bool,
}
struct Entry {
    side: Side,
    path: Option<String>,
    original: Option<String>,
    change: char,
    renamed: bool,
}

fn status(root: &Path) -> Result<Status> {
    no_external_filters(root)?;
    let bytes = complete(git(
        root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
            "--ignore-submodules=all",
            "--renames",
        ],
        768 * 1024,
    )?)?;
    if !bytes.is_empty() && bytes.last() != Some(&0) {
        return Err(Error::new("Incomplete Git status record."));
    }
    let mut records = bytes
        .strip_suffix(&[0])
        .unwrap_or(&bytes)
        .split(|b| *b == 0);
    let mut branch = None;
    let mut head = None;
    let mut files = Vec::new();
    let mut clipped = false;
    while let Some(record) = records.next() {
        if let Some(value) = record.strip_prefix(b"# branch.head ") {
            branch = Some(String::from_utf8_lossy(value).into_owned());
            continue;
        }
        if let Some(value) = record.strip_prefix(b"# branch.oid ") {
            head = Some(String::from_utf8_lossy(value).into_owned());
            continue;
        }
        if record.starts_with(b"# ") {
            continue;
        }
        let invalid = || Error::new("Unrecognized Git status record.");
        let kind = *record.first().ok_or_else(invalid)?;
        let fields = match kind {
            b'1' => 9,
            b'2' => 10,
            b'u' => 11,
            b'?' => 2,
            _ => return Err(invalid()),
        };
        let parts: Vec<_> = record.splitn(fields, |b| *b == b' ').collect();
        if parts.len() != fields {
            return Err(invalid());
        }
        let original = if kind == b'2' {
            Some(records.next().ok_or_else(invalid)?)
        } else {
            None
        };
        if files.len() >= PATH_LIMIT {
            clipped = true;
            continue;
        }
        let path = text_path(parts[fields - 1]);
        let has_original = original.is_some();
        let original = original.and_then(text_path);
        let mut append = |side, change: u8| {
            let renamed = has_original && change == b'R';
            files.push(Entry {
                side,
                path: path.clone(),
                original: if renamed { original.clone() } else { None },
                change: char::from(change),
                renamed,
            })
        };
        match kind {
            b'?' => append(Side::Untracked, b'?'),
            b'u' => append(Side::Conflicted, b'U'),
            _ => {
                let [index, worktree] = parts[1] else {
                    return Err(invalid());
                };
                if *index != b'.' {
                    append(Side::Staged, *index);
                }
                if *worktree != b'.' {
                    append(Side::Unstaged, *worktree);
                }
            }
        }
    }
    Ok(Status {
        branch: branch.ok_or_else(|| Error::new("Git did not report a branch."))?,
        head: head.ok_or_else(|| Error::new("Git did not report HEAD."))?,
        files,
        clipped,
    })
}

fn text_path(bytes: &[u8]) -> Option<String> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|text| text.len() <= 2048)
        .map(str::to_owned)
}

/// Counts status entries, not distinct paths across both index and worktree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorktreeChanges {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
}

pub(crate) fn return_state(root: &Path) -> Result<(Option<String>, Option<WorktreeChanges>)> {
    // Reuse the inspector's read-only Git settings, filter check and bounds.
    let state = status(root)?;
    let revision = crate::core::valid_revision(&state.head).then_some(state.head);
    if state.clipped {
        return Ok((revision, None));
    }
    let mut changes = WorktreeChanges::default();
    for entry in state.files {
        match entry.side {
            Side::Staged => changes.staged += 1,
            Side::Unstaged => changes.unstaged += 1,
            Side::Untracked => changes.untracked += 1,
            Side::Conflicted => changes.conflicted += 1,
        }
    }
    Ok((revision, Some(changes)))
}

fn review(root: &Path) -> Result<View> {
    let state = status(root)?;
    let mut rows = Vec::new();
    for side in [
        Side::Staged,
        Side::Unstaged,
        Side::Conflicted,
        Side::Untracked,
    ] {
        for entry in state.files.iter().filter(|entry| entry.side == side) {
            let mut detail = entry.change.to_string();
            let mut actions = Vec::new();
            let label = match &entry.path {
                Some(path) if !entry.renamed || entry.original.is_some() => {
                    let target = json!(Target {
                        side,
                        path: path.clone(),
                        original: entry.original.clone(),
                        head: state.head.clone(),
                    });
                    if side == Side::Untracked {
                        actions.push(action("preview", "Preview File", json!(path)));
                    } else {
                        actions.push(action("diff", "Open Diff", target.clone()));
                    }
                    match side {
                        Side::Staged => actions.push(action("unstage", "Unstage File", target)),
                        Side::Unstaged | Side::Untracked => {
                            actions.push(action("stage", "Stage File", target))
                        }
                        Side::Conflicted => {}
                    }
                    if side != Side::Untracked && entry.change != 'D' {
                        actions.push(action("preview", "Preview File", json!(path)));
                    }
                    if let Some(original) = &entry.original {
                        detail.push_str(&format!(" · from {}", display_path(original)));
                    }
                    display_path(path)
                }
                _ => "Unsupported filename encoding or length".into(),
            };
            rows.push(Row {
                group: side.label().into(),
                label,
                detail,
                lanes: vec![],
                actions,
            });
        }
    }
    let state_label = if rows.is_empty() {
        "\nNo file changes."
    } else {
        ""
    };
    Ok(View {
        title: "Git: Review Worktree".into(),
        text: format!(
            "{}\nBranch: {} · HEAD: {}{state_label}\nSubmodule changes are excluded.{}",
            display_path(&root.to_string_lossy()),
            state.branch,
            state.head,
            if state.clipped {
                "\nMore paths exist; the result is limited."
            } else {
                ""
            }
        ),
        rows,
    })
}

fn display_path(path: &str) -> String {
    path.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}
fn action(command: &str, label: &str, input: Value) -> Action {
    Action {
        command: command.into(),
        label: label.into(),
        input,
    }
}

fn path_arg(path: &str) -> Result<&str> {
    if path.is_empty()
        || path.len() > 2048
        || path.contains('\0')
        || path.ends_with('/')
        || !Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(Error::new("Expected a file path within this worktree."));
    }
    Ok(path)
}

fn target_paths(target: &Target) -> Result<Vec<&str>> {
    let mut paths = vec![path_arg(&target.path)?];
    if let Some(original) = &target.original {
        paths.push(path_arg(original)?);
    }
    Ok(paths)
}

fn diff(root: &Path, target: Target) -> Result<View> {
    if target.side == Side::Untracked {
        return Err(Error::new("Untracked files do not have a Git diff."));
    }
    no_external_filters(root)?;
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
    ];
    if target.side == Side::Staged {
        args.push("--cached");
    }
    args.push("--");
    args.extend(target_paths(&target)?);
    let output = git(root, &args, PATCH_LIMIT)?;
    if !output.truncated && !output.status.success() {
        return Err(git_error(&output));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(View {
        title: format!("Git: {} Diff", target.side.label()),
        text: format!(
            "{}\n{}\n\n{}{}",
            root.display(),
            display_path(&target.path),
            if text.is_empty() {
                "No patch for this path. Refresh the worktree if it changed."
            } else {
                &text
            },
            if output.truncated {
                "\n[Patch truncated]"
            } else {
                ""
            }
        ),
        rows: vec![],
    })
}

fn index(root: &Path, target: Target, stage: bool) -> Result<View> {
    let paths = target_paths(&target)?;
    let state = status(root)?;
    let valid_side = if stage {
        matches!(target.side, Side::Unstaged | Side::Untracked)
    } else {
        target.side == Side::Staged
    };
    if !valid_side
        || state.head != target.head
        || !state.files.iter().any(|entry| {
            entry.side == target.side
                && entry.path.as_ref() == Some(&target.path)
                && entry.original == target.original
        })
    {
        return Err(Error::new(
            "That file changed since the last review. Refresh and choose it again.",
        ));
    }
    let mut args = if stage {
        check_write_attributes(root, &paths)?;
        vec!["add", "--"]
    } else if state.head == "(initial)" {
        vec!["rm", "--cached", "--force", "--"]
    } else {
        vec!["reset", "--quiet", "HEAD", "--"]
    };
    args.extend(paths);
    complete(process::run(
        &mut write_git(root, &args)?,
        &[],
        8192,
        Duration::from_secs(4),
        None,
        false,
    )?)?;
    review(root).map_err(|error| {
        Error::new(format!(
            "Index updated, but the review could not refresh: {error}"
        ))
    })
}

fn write_git(root: &Path, args: &[&str]) -> Result<std::process::Command> {
    let mut command = crate::core::git_command(root)?;
    command
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .args(args);
    Ok(command)
}

fn check_write_attributes(root: &Path, paths: &[&str]) -> Result<()> {
    let mut args = vec!["check-attr", "-z", "filter", "--"];
    args.extend_from_slice(paths);
    let bytes = complete(process::run(
        &mut write_git(root, &args)?,
        &[],
        8192,
        Duration::from_secs(4),
        None,
        false,
    )?)?;
    let fields: Vec<_> = bytes
        .strip_suffix(&[0])
        .unwrap_or(&bytes)
        .split(|byte| *byte == 0)
        .collect();
    if fields.len() != paths.len() * 3
        || fields
            .chunks_exact(3)
            .any(|field| field[1] != b"filter" || !matches!(field[2], b"unspecified" | b"unset"))
    {
        return Err(Error::new(
            "This path uses a Git filter. Stage it through the worktree terminal instead.",
        ));
    }
    Ok(())
}

fn commit(root: &Path, hash: &str) -> Result<View> {
    let view = inspect(&Request {
        version: crate::VERSION,
        kind: Selection::Commit,
        value: hash.into(),
        directory: Some(root.to_string_lossy().into_owned()),
        pane: None,
    })?;
    Ok(View {
        title: view.title,
        text: format!("Merge diffs use the first parent.\n\n{}", view.text),
        rows: vec![],
    })
}

fn history(root: &Path) -> Result<View> {
    let head = git(root, &["rev-parse", "--verify", "--quiet", "HEAD"], 1024)?;
    let has_head = head.status.success();
    if !has_head && (head.status.code() != Some(1) || !head.stderr.is_empty()) {
        return Err(git_error(&head));
    }
    let branch = git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"], 4096)?;
    let branch = if branch.status.code() == Some(1) && branch.stderr.is_empty() {
        "Detached HEAD".into()
    } else {
        let name = complete(branch)?;
        format!(
            "Branch: {}",
            String::from_utf8_lossy(&name).trim_end_matches('\n')
        )
    };
    let mut args = vec![
        "log",
        "--graph",
        "--topo-order",
        "--no-color",
        "--no-show-signature",
        "--no-notes",
        "--decorate=short",
        "--format=format:%x1e%H%x00%P%x00%D%x00%s",
        "-n",
    ];
    let limit = (HISTORY_LIMIT + 1).to_string();
    args.push(&limit);
    args.extend(["HEAD", "--"]);
    const OUTPUT_LIMIT: usize = 768 * 1024;
    let mut draw_lanes = has_head;
    let bytes = if has_head {
        let output = git(root, &args, OUTPUT_LIMIT)?;
        if output.truncated {
            args.remove(1); // Retry without --graph; never parse a partial record.
            draw_lanes = false;
            complete(git(root, &args, OUTPUT_LIMIT)?)?
        } else {
            complete(output)?
        }
    } else {
        Vec::new()
    };
    let mut parents_by_row = Vec::new();
    let mut rows: Vec<Row> = Vec::new();
    let mut limited = false;
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let Some(marker) = line.iter().position(|byte| *byte == 0x1e) else {
            if !line.iter().copied().all(graph_byte) {
                return Err(Error::new("Unexpected output in the Git graph."));
            }
            if let Some(row) = rows.last_mut().filter(|_| draw_lanes) {
                if row.lanes.len() == 128 || line.trim_ascii_end().len() > 160 {
                    draw_lanes = false;
                } else {
                    row.lanes.push(lane_line(line));
                }
            }
            continue;
        };
        if rows.len() == HISTORY_LIMIT {
            limited = true;
            break;
        }
        let graph = &line[..marker];
        if !graph.is_empty() && (!graph.contains(&b'*') || !graph.iter().copied().all(graph_byte)) {
            return Err(Error::new("Invalid Git graph lane."));
        }
        draw_lanes &= graph.trim_ascii_end().len() <= 160;
        let fields: Vec<_> = line[marker + 1..].splitn(4, |byte| *byte == 0).collect();
        let [id, parents, refs, subject]: [&[u8]; 4] = fields
            .try_into()
            .map_err(|_| Error::new("Incomplete Git history record."))?;
        let id = std::str::from_utf8(id).map_err(|_| Error::new("Invalid Git commit ID."))?;
        let parents = std::str::from_utf8(parents)
            .map_err(|_| Error::new("Invalid Git parent IDs."))?
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        if !oid(id) || parents.iter().any(|parent| !oid(parent)) {
            return Err(Error::new("Invalid Git graph ID."));
        }
        let refs = String::from_utf8_lossy(refs);
        let subject = String::from_utf8_lossy(subject);
        let parent_labels = parents
            .iter()
            .take(16)
            .map(|parent| &parent[..12])
            .collect::<Vec<_>>()
            .join(" ");
        rows.push(Row {
            group: "Commits".into(),
            label: if subject.is_empty() {
                "(No commit message)".into()
            } else {
                subject.chars().take(240).collect()
            },
            lanes: if draw_lanes {
                vec![lane_line(graph)]
            } else {
                vec![]
            },
            detail: format!(
                "{} · {}{}{}",
                &id[..12],
                refs.chars().take(800).collect::<String>(),
                if refs.is_empty() { "" } else { " · " },
                if parents.is_empty() {
                    "root".into()
                } else {
                    format!("parents: {parent_labels}")
                }
            ),
            actions: vec![action("commit", "Open Commit", json!(id))],
        });
        parents_by_row.push((id, parents));
    }
    let visible: std::collections::HashSet<_> = parents_by_row.iter().map(|(id, _)| *id).collect();
    for (row, (_, parents)) in rows.iter_mut().zip(&parents_by_row) {
        if !draw_lanes {
            row.lanes.clear();
        }
        if parents.iter().any(|parent| !visible.contains(parent)) {
            row.detail.push_str(" · parent outside view");
        }
    }
    let note = if rows.is_empty() {
        "No commits on this branch yet.".into()
    } else if limited {
        format!("First {HISTORY_LIMIT} commits from HEAD. Older parents may be outside this view.")
    } else {
        format!(
            "{} {}",
            rows.len(),
            if rows.len() == 1 { "commit" } else { "commits" }
        )
    };
    let graph_note = if has_head && !draw_lanes {
        "\nGraph too complex to draw here. Commit details are still available."
    } else {
        ""
    };
    Ok(View {
        title: "Git: History".into(),
        text: format!(
            "{}\n{branch}\n{note}{graph_note}",
            display_path(&root.to_string_lossy())
        ),
        rows,
    })
}

fn graph_byte(byte: u8) -> bool {
    b" *|/\\-_.".contains(&byte)
}

fn lane_line(bytes: &[u8]) -> String {
    bytes
        .trim_ascii_end()
        .iter()
        .copied()
        .map(char::from)
        .collect()
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
