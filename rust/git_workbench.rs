use crate::{
    inspect,
    plugin::{self, Action, Invocation, Row, View},
    process, resolve_worktree, Error, Request, Result, Selection,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};

const PATH_LIMIT: usize = 230;
/// Commits Git Graph shows at first, and at most when asked for more.
const HISTORY_LIMIT: usize = 200;
const HISTORY_MOST: usize = 900;
/// Graph columns Git Graph draws; lanes past them are counted, not drawn.
const GRAPH_DRAWN: usize = 16;
const PATCH_LIMIT: usize = 384 * 1024;

/// Host-owned binding, never advertised as a capability in a plugin manifest.
/// The plugin loader reserves bundled IDs and resolves their shipped executables.
pub fn graph_review(provider: &str, command: &plugin::PluginCommand) -> Option<&'static str> {
    (provider == "kajo.git" && command.id == "history" && !command.confirm).then_some("review")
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
        "history" => history(&root, &request.input),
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
                ..View::default()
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
                graph: None,
                marks: vec![],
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
        compact: true,
        ..View::default()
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
        ..View::default()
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
        ..View::default()
    })
}

/// How many commits to show: the request's `{"limit": n}`, or the default.
fn history_limit(input: &Value) -> Result<usize> {
    let refused = || Error::new(format!("Show between 1 and {HISTORY_MOST} commits."));
    match input {
        Value::Null => Ok(HISTORY_LIMIT),
        input => input["limit"]
            .as_u64()
            .and_then(|limit| usize::try_from(limit).ok())
            .filter(|limit| (1..=HISTORY_MOST).contains(limit))
            .ok_or_else(refused),
    }
}

/// A worktree of this clone other than the one asked about: its folder's
/// name and the commit checked out there.
struct Elsewhere {
    name: String,
    head: String,
}

/// The other worktrees of this clone, from `git worktree list --porcelain
/// -z`, and the HEAD of each. Bare and prunable entries without a HEAD are
/// left out.
fn other_worktrees(root: &Path) -> Result<Vec<Elsewhere>> {
    let listed = complete(git(
        root,
        &["worktree", "list", "--porcelain", "-z"],
        256 * 1024,
    )?)?;
    let here = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut found = Vec::new();
    let (mut path, mut head) = (None::<PathBuf>, None::<String>);
    for field in listed.split(|byte| *byte == 0) {
        if field.is_empty() {
            if let (Some(path), Some(head)) = (path.take(), head.take()) {
                if path.canonicalize().unwrap_or_else(|_| path.clone()) != here {
                    let name = path
                        .file_name()
                        .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
                        .into_owned();
                    found.push(Elsewhere { name, head });
                }
            }
            continue;
        }
        let field = String::from_utf8_lossy(field);
        if let Some(value) = field.strip_prefix("worktree ") {
            path = Some(PathBuf::from(value));
        } else if let Some(value) = field
            .strip_prefix("HEAD ")
            // An unborn branch's worktree reports the all-zero ID: no commit.
            .filter(|value| oid(value) && value.bytes().any(|byte| byte != b'0'))
        {
            head = Some(value.to_string());
        }
    }
    Ok(found)
}

/// `text` within `MARK_BYTES`, whole characters, with `…` where it was cut.
fn mark_text(text: &str) -> String {
    let text = display_path(text);
    if text.len() <= plugin::MARK_BYTES {
        return text;
    }
    let mut kept = String::new();
    for ch in text.chars() {
        if kept.len() + ch.len_utf8() + '…'.len_utf8() > plugin::MARK_BYTES {
            break;
        }
        kept.push(ch);
    }
    kept.push('…');
    kept
}

/// The marks of one commit: HEAD if it is this worktree's, the branches,
/// remote branches and tags at it (`%D` with full ref names), then the
/// other worktrees checked out at it. At most `MARK_LIMIT`: past that, the
/// last says how many more there are.
fn commit_marks(
    id: &str,
    head: Option<&str>,
    refs: &str,
    elsewhere: &[Elsewhere],
) -> Vec<plugin::Mark> {
    use plugin::{Mark, Tone};
    let mark = |text: &str, tone| Mark {
        text: mark_text(text),
        tone,
    };
    let mut marks = Vec::new();
    if head == Some(id) {
        marks.push(mark("HEAD", Tone::Accent));
    }
    for name in refs.split(", ").filter(|name| !name.is_empty()) {
        if let Some(branch) = name.strip_prefix("HEAD -> refs/heads/") {
            marks.push(mark(branch, Tone::Accent));
        } else if let Some(branch) = name.strip_prefix("refs/heads/") {
            marks.push(mark(branch, Tone::Plain));
        } else if let Some(remote) = name.strip_prefix("refs/remotes/") {
            // A remote's HEAD (`<remote>/HEAD`) only names its default
            // branch, already marked; a branch such as `topic/HEAD` is real.
            if remote.split_once('/').map(|(_, branch)| branch) != Some("HEAD") {
                marks.push(mark(remote, Tone::Quiet));
            }
        } else if let Some(tag) = name.strip_prefix("tag: refs/tags/") {
            marks.push(mark(&format!("tag {tag}"), Tone::Quiet));
        }
    }
    for other in elsewhere.iter().filter(|other| other.head == id) {
        marks.push(mark(&format!("worktree {}", other.name), Tone::Plain));
    }
    if marks.len() > plugin::MARK_LIMIT {
        let more = marks.len() - (plugin::MARK_LIMIT - 1);
        marks.truncate(plugin::MARK_LIMIT - 1);
        marks.push(mark(&format!("+{more} more"), Tone::Quiet));
    }
    marks
}

/// The rows of `records`, laid out with `head` in column 0: each commit's
/// subject, its ID and parents (and whether one is outside these records),
/// its marks and its graph cell.
fn commit_rows(records: &[Record], head: Option<&str>, elsewhere: &[Elsewhere]) -> Vec<Row> {
    let commits: Vec<crate::graph::Commit<'_>> = records
        .iter()
        .map(|record| crate::graph::Commit {
            id: &record.id,
            parents: &record.parents,
        })
        .collect();
    let cells = crate::graph::layout_from(&commits, GRAPH_DRAWN, head);
    let visible: std::collections::HashSet<_> =
        records.iter().map(|record| record.id.as_str()).collect();
    records
        .iter()
        .zip(cells)
        .map(|(record, cell)| {
            let parents = record
                .parents
                .iter()
                .take(16)
                .map(|parent| &parent[..12])
                .collect::<Vec<_>>()
                .join(" ");
            let outside = record
                .parents
                .iter()
                .any(|parent| !visible.contains(parent.as_str()));
            Row {
                group: "Commits".into(),
                label: if record.subject.is_empty() {
                    "(No commit message)".into()
                } else {
                    record.subject.chars().take(240).collect()
                },
                detail: format!(
                    "{} · {}{}",
                    &record.id[..12],
                    if record.parents.is_empty() {
                        "root".into()
                    } else {
                        format!("parents: {parents}")
                    },
                    if outside {
                        " · parent outside view"
                    } else {
                        ""
                    }
                ),
                lanes: vec![],
                marks: commit_marks(&record.id, head, &record.refs, elsewhere),
                graph: Some(cell),
                actions: vec![action("commit", "Open Commit", json!(record.id))],
            }
        })
        .collect()
}

/// A row's bytes in a reply: its JSON and a separator.
fn row_bytes(row: &Row) -> usize {
    serde_json::to_vec(row).map_or(usize::MAX / 2, |bytes| bytes.len()) + 1
}

/// Which records to keep, in order, so their rows (`sizes`) fit in `room`:
/// the first ones, and HEAD's (`head`) always, added last when the cut falls
/// before it. Also says whether HEAD was moved there.
fn fit_records(sizes: &[usize], head: Option<usize>, room: usize) -> (Vec<usize>, bool) {
    let mut used = head.map_or(0, |index| sizes[index]);
    let mut keep = Vec::new();
    for (index, &size) in sizes.iter().enumerate() {
        if Some(index) == head {
            keep.push(index);
            continue;
        }
        if used + size > room {
            break;
        }
        used += size;
        keep.push(index);
    }
    let moved = head.is_some_and(|head| !keep.contains(&head));
    keep.extend(head.filter(|_| moved));
    (keep, moved)
}

/// One commit as Git Graph reads it.
struct Record {
    id: String,
    parents: Vec<String>,
    refs: String,
    subject: String,
}

/// The bytes of `git log` Git Graph reads.
const HISTORY_BYTES: usize = 768 * 1024;

/// The first `window` commits of every local branch, `head` and the other
/// worktrees' heads, in topological order; whether there were more; and
/// whether Git's output passed the bytes Kajo reads, in which case only the
/// whole records before the cut are kept.
fn read_history(
    root: &Path,
    window: usize,
    head: Option<&str>,
    elsewhere: &[Elsewhere],
) -> Result<(Vec<Record>, bool, bool)> {
    let count = (window + 1).to_string();
    let mut args = vec![
        "log",
        "--topo-order",
        "--no-color",
        "--no-show-signature",
        "--no-notes",
        "--decorate=full",
        "--format=format:%x1e%H%x00%P%x00%D%x00%s",
        "-n",
        &count,
        "--branches",
    ];
    args.extend(head);
    args.extend(elsewhere.iter().map(|other| other.head.as_str()));
    args.push("--");
    let output = git(root, &args, HISTORY_BYTES)?;
    let (bytes, cut) = if output.truncated {
        let mut bytes = output.stdout;
        let end = bytes.iter().rposition(|byte| *byte == b'\n').unwrap_or(0);
        bytes.truncate(end);
        (bytes, true)
    } else {
        (complete(output)?, false)
    };
    let mut records = Vec::new();
    let mut limited = cut;
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let Some(line) = line.strip_prefix(&[0x1e]) else {
            return Err(Error::new("Unexpected output in the Git history."));
        };
        if records.len() == window {
            limited = true;
            break;
        }
        let fields: Vec<_> = line.splitn(4, |byte| *byte == 0).collect();
        let [id, parents, refs, subject]: [&[u8]; 4] = fields
            .try_into()
            .map_err(|_| Error::new("Incomplete Git history record."))?;
        let id = std::str::from_utf8(id).map_err(|_| Error::new("Invalid Git commit ID."))?;
        let parents: Vec<String> = std::str::from_utf8(parents)
            .map_err(|_| Error::new("Invalid Git parent IDs."))?
            .split_ascii_whitespace()
            .map(str::to_string)
            .collect();
        if !oid(id) || parents.iter().any(|parent| !oid(parent)) {
            return Err(Error::new("Invalid Git graph ID."));
        }
        records.push(Record {
            id: id.to_string(),
            parents,
            refs: String::from_utf8_lossy(refs).chars().take(4000).collect(),
            subject: String::from_utf8_lossy(subject).into_owned(),
        });
    }
    Ok((records, limited, cut))
}

/// The one commit `id`, read as `read_history` reads each.
fn read_commit(root: &Path, id: &str) -> Result<Record> {
    let output = complete(git(
        root,
        &[
            "log",
            "--no-walk",
            "--no-color",
            "--no-show-signature",
            "--no-notes",
            "--decorate=full",
            "--format=format:%H%x00%P%x00%D%x00%s",
            id,
            "--",
        ],
        64 * 1024,
    )?)?;
    let fields: Vec<_> = output.splitn(4, |byte| *byte == 0).collect();
    let [found, parents, refs, subject]: [&[u8]; 4] = fields
        .try_into()
        .map_err(|_| Error::new("Incomplete Git history record."))?;
    let parents: Vec<String> = String::from_utf8_lossy(parents)
        .split_ascii_whitespace()
        .map(str::to_string)
        .collect();
    if found != id.as_bytes() || parents.iter().any(|parent| !oid(parent)) {
        return Err(Error::new("Invalid Git graph ID."));
    }
    let subject = String::from_utf8_lossy(subject);
    Ok(Record {
        id: id.to_string(),
        parents,
        refs: String::from_utf8_lossy(refs).chars().take(4000).collect(),
        subject: subject.trim_end_matches('\n').to_string(),
    })
}

fn history(root: &Path, input: &Value) -> Result<View> {
    let limit = history_limit(input)?;
    let head = git(root, &["rev-parse", "--verify", "--quiet", "HEAD"], 1024)?;
    let has_head = head.status.success();
    if !has_head && (head.status.code() != Some(1) || !head.stderr.is_empty()) {
        return Err(git_error(&head));
    }
    let head_id = has_head.then(|| String::from_utf8_lossy(&head.stdout).trim().to_string());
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
    let elsewhere = other_worktrees(root)?;
    // The window widens, up to the most Git Graph shows, until it reaches
    // this worktree's HEAD, wherever busier branches put it.
    let mut window = limit;
    let mut widened = false;
    let (mut records, limited, cut) = loop {
        let read = read_history(root, window, head_id.as_deref(), &elsewhere)?;
        let reached = head_id
            .as_deref()
            .is_none_or(|head| read.0.iter().any(|record| record.id == head));
        if reached || !read.1 || read.2 || window >= HISTORY_MOST {
            break read;
        }
        window = (window * 2).min(HISTORY_MOST);
        widened = true;
    };
    // Past every window: show HEAD itself last. Everything above it comes
    // before it in topological order, so its children's lines still join it.
    let mut last = false;
    let mut unreadable_head = false;
    if let Some(head) = head_id.as_deref() {
        if !records.iter().any(|record| record.id == head) {
            // A HEAD that cannot be read leaves the commits read as they are.
            match read_commit(root, head) {
                Ok(record) => {
                    records.push(record);
                    last = true;
                }
                Err(_) => unreadable_head = true,
            }
        }
    }
    // Wide graphs at 900 commits can pass one reply. Keep the commits whose
    // rows fit, and HEAD always (last, when the cut falls before it); then
    // lay out only what is kept, so lanes and parent labels match the view.
    let text_room = 64 * 1024;
    let mut rows = commit_rows(&records, head_id.as_deref(), &elsewhere);
    let sizes: Vec<usize> = rows.iter().map(row_bytes).collect();
    let head_at = head_id
        .as_deref()
        .and_then(|head| records.iter().position(|record| record.id == head));
    let (keep, moved) = fit_records(&sizes, head_at, plugin::REPLY_LIMIT - text_room);
    let dropped = records.len() - keep.len();
    if dropped > 0 {
        let mut all: Vec<Option<Record>> = records.into_iter().map(Some).collect();
        records = keep.iter().filter_map(|&index| all[index].take()).collect();
        rows = commit_rows(&records, head_id.as_deref(), &elsewhere);
        last |= moved;
    }
    let shown = rows.len();
    // HEAD was among the commits Git gave, not added after them.
    let reached = !last
        && head_id
            .as_deref()
            .is_some_and(|head| records.iter().any(|record| record.id == head));
    // Open with this worktree's HEAD selected, wherever newer tips put it.
    let focus = head_id.as_deref().and_then(|head| {
        rows.iter().position(|row| {
            row.actions
                .first()
                .is_some_and(|action| action.input == head)
        })
    });
    let next = (window * 2).min(HISTORY_MOST);
    // Past the byte cap a longer window reads the same prefix: no offer.
    // Nor once rows were left out to fit one reply.
    if limited && !cut && dropped == 0 && next > shown {
        rows.push(Row {
            group: "Commits".into(),
            label: "Show older commits".into(),
            detail: format!("{shown} shown; show the first {next}"),
            lanes: vec![],
            graph: None,
            marks: vec![],
            actions: vec![action(
                "history",
                "Show Older Commits",
                json!({"limit": next}),
            )],
        });
    }
    let mut note = if shown == 0 {
        "No commits yet.".to_string()
    } else if limited {
        format!("First {shown} commits from every local branch and worktree.")
    } else {
        format!(
            "{shown} {} from every local branch and worktree.",
            if shown == 1 { "commit" } else { "commits" }
        )
    };
    if widened && reached && !last {
        note.push_str(" The window widened to reach this worktree's HEAD.");
    }
    if last {
        note.push_str(" This worktree's HEAD comes after them and is shown last.");
    }
    if unreadable_head {
        note.push_str(" This worktree's HEAD comes after them and could not be read.");
    }
    Ok(View {
        title: "Git: History".into(),
        text: format!(
            "{}\n{branch}\n{note}",
            display_path(&root.to_string_lossy())
        ),
        rows,
        partial: if cut {
            Some(format!(
                "Git's history was longer than Kajo reads ({} KiB): older commits are not shown.",
                HISTORY_BYTES / 1024
            ))
        } else if dropped > 0 {
            Some(format!(
                "{dropped} older commits did not fit in one reply and are not shown."
            ))
        } else {
            None
        },
        compact: true,
        focus,
    })
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_past_one_reply_are_cut_and_head_is_always_kept() {
        let sizes = [10, 10, 10, 10, 10];
        // No HEAD: the first rows that fit.
        assert_eq!(fit_records(&sizes, None, 25), (vec![0, 1], false));
        // HEAD inside what fits stays where it is.
        assert_eq!(fit_records(&sizes, Some(1), 30), (vec![0, 1, 2], false));
        // HEAD past the cut comes last, its room taken first.
        assert_eq!(fit_records(&sizes, Some(4), 30), (vec![0, 1, 4], true));
        // Everything fits: nothing moves.
        assert_eq!(
            fit_records(&sizes, Some(4), 100),
            (vec![0, 1, 2, 3, 4], false)
        );
    }
}
