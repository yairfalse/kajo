//! Directory-scoped observations, not a log of terminal activity.
pub use crate::git_workbench::WorktreeChanges;
use crate::{core, Error, Result, ViewData};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const VERSION: u32 = 1;
pub(crate) const STORE_LIMIT: usize = 2 * 1024 * 1024;
const RECORD_LIMIT: usize = 96;
const EVIDENCE_LIMIT: usize = 8 * 1024;
const EVIDENCE_COUNT: usize = 16;
const NOTE_LIMIT: usize = 1000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Publication,
    Attention,
    TerminalExit,
    Note,
    Question,
    Decision,
    Bookmark,
}

/// Correlation only. Neither value is a socket credential, process ID or proof
/// of publisher identity.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub terminal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
}

/// A tool names the checkout it wants reviewed independently of its pane.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewHandoff {
    pub worktree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

impl ReviewHandoff {
    fn worktree(&self) -> Result<&Path> {
        let path = Path::new(workspace_key(&self.worktree)?);
        if core::resolve_worktree(path)? != self.worktree {
            return Err(Error::new(
                "The review worktree has moved or is no longer available.",
            ));
        }
        Ok(path)
    }

    pub fn check(&self, data: &Path) -> Result<()> {
        self.worktree()?;
        if let Some(reference) = &self.diagnostic {
            saved_result(&load(data)?, reference, Some(&self.worktree))?;
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Diff,
    Diagnostic,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    Note,
    Question,
    Decision,
    Bookmark,
}

impl From<NoteKind> for RecordKind {
    fn from(kind: NoteKind) -> Self {
        match kind {
            NoteKind::Note => Self::Note,
            NoteKind::Question => Self::Question,
            NoteKind::Decision => Self::Decision,
            NoteKind::Bookmark => Self::Bookmark,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Record {
    pub id: u64,
    pub timestamp: u64,
    pub kind: RecordKind,
    pub text: String,
    pub outstanding: bool,
    pub has_evidence: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewHandoff>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Checkpoint {
    pub through: u64,
    pub timestamp: u64,
    pub revision: Option<String>,
    pub changes: Option<WorktreeChanges>,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub through: u64,
    pub checkpoint: Option<Checkpoint>,
    pub revision: Option<String>,
    pub revision_status: String,
    pub changes: Option<WorktreeChanges>,
    pub records: Vec<Record>,
    /// Record IDs as Return shows them, so both desktops group alike.
    pub groups: Vec<Group>,
    pub history_trimmed: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review_diagnostics: Vec<u64>,
}

/// A Return section. Outstanding attention comes first; new publications are
/// kept apart from earlier material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupKind {
    Attention,
    NewPublications,
    TerminalExits,
    Notes,
    EarlierPublications,
    EarlierActivity,
}

impl GroupKind {
    const ORDER: [Self; 6] = [
        Self::Attention,
        Self::NewPublications,
        Self::TerminalExits,
        Self::Notes,
        Self::EarlierPublications,
        Self::EarlierActivity,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Attention => "Needs Attention",
            Self::NewPublications => "New Tool Publications",
            Self::TerminalExits => "Observed Terminal Exits",
            Self::Notes => "Notes",
            Self::EarlierPublications => "Earlier Tool Publications",
            Self::EarlierActivity => "Earlier Activity",
        }
    }

    /// `seen` is the last checkpoint's record ID, or 0 without one.
    fn of(record: &Record, seen: u64) -> Self {
        match record.kind {
            RecordKind::Attention if record.outstanding => Self::Attention,
            RecordKind::Publication if record.id > seen => Self::NewPublications,
            RecordKind::Publication => Self::EarlierPublications,
            RecordKind::TerminalExit if record.id > seen => Self::TerminalExits,
            RecordKind::Attention | RecordKind::TerminalExit => Self::EarlierActivity,
            RecordKind::Note
            | RecordKind::Question
            | RecordKind::Decision
            | RecordKind::Bookmark => Self::Notes,
        }
    }
}

/// The records in one Return section, newest first. Empty sections are omitted.
#[derive(Debug, Serialize)]
pub struct Group {
    pub kind: GroupKind,
    pub title: &'static str,
    pub records: Vec<u64>,
}

fn groups(records: &[Record], checkpoint: Option<&Checkpoint>) -> Vec<Group> {
    let seen = checkpoint.map_or(0, |point| point.through);
    GroupKind::ORDER
        .into_iter()
        .map(|kind| Group {
            kind,
            title: kind.title(),
            records: records
                .iter()
                .filter(|record| GroupKind::of(record, seen) == kind)
                .map(|record| record.id)
                .collect(),
        })
        .filter(|group| !group.records.is_empty())
        .collect()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Action {
    Checkpoint {
        through: u64,
        revision: Option<String>,
        changes: Option<WorktreeChanges>,
    },
    SaveNote {
        id: Option<u64>,
        kind: NoteKind,
        text: String,
    },
    RemoveNote {
        id: u64,
    },
    DismissAttention {
        id: u64,
    },
    Clear,
}

impl Snapshot {
    pub fn mark_reviewed(&self) -> Action {
        Action::Checkpoint {
            through: self.through,
            revision: self.revision.clone(),
            changes: self.changes,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Area {
    checkpoint: Option<Checkpoint>,
    records: Vec<Record>,
    evidence: BTreeMap<u64, Box<RawValue>>,
    history_trimmed: bool,
}

#[derive(Deserialize, Serialize)]
struct Store {
    version: u32,
    through: u64,
    areas: BTreeMap<String, Area>,
}

fn store_path(data: &Path) -> std::path::PathBuf {
    data.join("context.json")
}

fn load(data: &Path) -> Result<Store> {
    match crate::paths::read_optional(&store_path(data), STORE_LIMIT) {
        Ok(Some(bytes)) => {
            let store: Store = serde_json::from_slice(&bytes)
                .map_err(|error| Error::new(format!("Cannot read context.json: {error}")))?;
            if store.version != VERSION {
                return Err(Error::new("Unsupported context.json version."));
            }
            Ok(store)
        }
        Ok(None) => Ok(Store {
            version: VERSION,
            through: 0,
            areas: BTreeMap::new(),
        }),
        Err(error) => Err(error),
    }
}

fn workspace_key(workspace: &str) -> Result<&str> {
    if !Path::new(workspace).is_absolute()
        || workspace.len() > 4096
        || workspace.chars().any(char::is_control)
    {
        return Err(Error::new("Context needs an absolute local directory."));
    }
    Ok(workspace)
}

fn update(data: &Path, edit: impl FnOnce(&mut Store) -> Result<()>) -> Result<()> {
    // Rename makes snapshots atomic; a separate lock serializes read/modify/write.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(data.join("context.lock"))?;
    if !lock.metadata()?.is_file() {
        return Err(Error::new("The context lock is not a regular file."));
    }
    lock.lock()?;
    let mut store = load(data)?;
    let existing = store.through;
    edit(&mut store)?;
    let bytes = store.fit(existing)?;
    core::save_atomic(&store_path(data), |output| {
        output.write_all(&bytes)?;
        output.write_all(b"\n")?;
        Ok(())
    })
}

/// Read durable attention without probing the filesystem or Git for each root.
pub fn attention_roots(data: &Path) -> Result<Vec<String>> {
    load(data)?
        .areas
        .into_iter()
        .filter(|(_, area)| {
            area.records
                .iter()
                .any(|record| record.kind == RecordKind::Attention && record.outstanding)
        })
        .map(|(root, _)| {
            workspace_key(&root)?;
            Ok(root)
        })
        .collect()
}

pub fn snapshot(data: &Path, workspace: &str) -> Result<Snapshot> {
    let workspace = workspace_key(workspace)?;
    let mut store = load(data)?;
    let review_diagnostics = store
        .areas
        .get(workspace)
        .into_iter()
        .flat_map(|area| &area.records)
        .filter_map(|record| {
            let review = record.review.as_ref()?;
            let reference = review.diagnostic.as_deref()?;
            find_saved_result(&store, reference, Some(&review.worktree)).map(|_| record.id)
        })
        .collect();
    let mut area = store.areas.remove(workspace).unwrap_or_default();
    let path = Path::new(workspace);
    let (revision, changes, revision_status) = if !path.is_dir() {
        (None, None, "Directory unavailable.")
    } else if let Ok((revision, changes)) = crate::git_workbench::return_state(path) {
        (revision, changes, "Git has no checked-out commit.")
    } else {
        // HEAD can still be read when full status is unsafe or over its bounds.
        (
            core::head_revision(path).ok(),
            None,
            "No Git revision available for this directory.",
        )
    };
    area.records.reverse();
    Ok(Snapshot {
        through: store.through,
        groups: groups(&area.records, area.checkpoint.as_ref()),
        checkpoint: area.checkpoint,
        revision,
        revision_status: revision_status.into(),
        changes,
        records: area.records,
        history_trimmed: area.history_trimmed,
        review_diagnostics,
    })
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn text(value: &str, limit: usize) -> Result<&str> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > limit
        || value
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(Error::new(format!(
            "Enter between 1 and {limit} UTF-8 bytes of text."
        )));
    }
    Ok(value)
}

impl Store {
    fn next(&mut self) -> Result<u64> {
        self.through = self
            .through
            .checked_add(1)
            .ok_or_else(|| Error::new("Context ID limit reached."))?;
        Ok(self.through)
    }

    /// Serialize under `STORE_LIMIT`, first removing the oldest tool output
    /// across all workspaces. Entries newer than `existing` are being saved
    /// now and are never removed to make room for themselves.
    fn fit(&mut self, existing: u64) -> Result<Vec<u8>> {
        loop {
            let bytes = serde_json::to_vec(self)?;
            if bytes.len() < STORE_LIMIT {
                return Ok(bytes);
            }
            // Removal sizes are estimates; the next pass measures again.
            let mut excess = bytes.len() + 1 - STORE_LIMIT;
            while excess > 0 {
                let freed = self.evict_oldest(existing)?.ok_or_else(|| {
                    Error::new(
                        "Return storage is full of notes and outstanding attention requests. \
                         Remove notes, dismiss requests or clear an old workspace's Return history.",
                    )
                })?;
                excess = excess.saturating_sub(freed);
            }
        }
    }

    /// Remove the oldest publication, observed exit or dismissed request in
    /// any workspace, with its evidence. Returns the bytes it held.
    fn evict_oldest(&mut self, existing: u64) -> Result<Option<usize>> {
        // Records are appended in ID order, so each area's first match is its oldest.
        let oldest = self
            .areas
            .iter()
            .filter_map(|(root, area)| {
                let index = area
                    .records
                    .iter()
                    .position(|item| item.id <= existing && item.evictable())?;
                Some((area.records[index].id, root, index))
            })
            .min()
            .map(|(_, root, index)| (root.clone(), index));
        let Some((root, index)) = oldest else {
            return Ok(None);
        };
        let area = self.areas.get_mut(&root).expect("the area was just found");
        let record = area.records.remove(index);
        let mut freed = serde_json::to_vec(&record)?.len() + 1;
        if let Some(evidence) = area.evidence.remove(&record.id) {
            freed += evidence.get().len() + record.id.to_string().len() + 4;
        }
        area.history_trimmed = true;
        Ok(Some(freed))
    }
}

impl Record {
    /// Tool output and settled requests; never a person's notes or a request
    /// still waiting for them.
    fn evictable(&self) -> bool {
        matches!(
            self.kind,
            RecordKind::Publication | RecordKind::TerminalExit
        ) || (self.kind == RecordKind::Attention && !self.outstanding)
    }
}

impl Area {
    fn append(&mut self, record: Record) -> Result<()> {
        if self.records.len() >= RECORD_LIMIT {
            let index = self
                .records
                .iter()
                .position(Record::evictable)
                .ok_or_else(|| {
                    Error::new(
                        "This workspace's context is full. Remove a note or dismiss a request.",
                    )
                })?;
            self.evidence.remove(&self.records.remove(index).id);
            self.history_trimmed = true;
        }
        self.records.push(record);
        Ok(())
    }
}

pub fn change(data: &Path, workspace: &str, action: Action) -> Result<()> {
    let workspace = workspace_key(workspace)?;
    update(data, |store| {
        if let Action::Clear = action {
            // Don't reuse IDs or allow an old view to mark a new publication reviewed.
            store.areas.remove(workspace);
            return Ok(());
        }
        let through = store.through;
        let new_id = if matches!(action, Action::SaveNote { id: None, .. }) {
            Some(store.next()?)
        } else {
            None
        };
        let area = store.areas.entry(workspace.into()).or_default();
        match action {
            Action::Checkpoint {
                through: reviewed,
                revision,
                changes,
            } => {
                if reviewed > through
                    || revision
                        .as_deref()
                        .is_some_and(|revision| !core::valid_revision(revision))
                {
                    return Err(Error::new("Refresh Return before saving the checkpoint."));
                }
                if area
                    .checkpoint
                    .as_ref()
                    .is_some_and(|previous| previous.through > reviewed)
                {
                    return Err(Error::new(
                        "A newer checkpoint already exists. Refresh Return.",
                    ));
                }
                area.checkpoint = Some(Checkpoint {
                    through: reviewed,
                    timestamp: timestamp(),
                    revision,
                    changes,
                });
            }
            Action::SaveNote {
                id,
                kind,
                text: note,
            } => {
                let note = text(&note, NOTE_LIMIT)?.to_owned();
                if let Some(id) = id {
                    let item = area
                        .records
                        .iter_mut()
                        .find(|item| item.id == id && is_note(item))
                        .ok_or_else(|| Error::new("This note is no longer available."))?;
                    item.kind = kind.into();
                    item.text = note;
                } else if let Some(id) = new_id {
                    area.append(Record {
                        id,
                        timestamp: timestamp(),
                        kind: kind.into(),
                        text: note,
                        outstanding: false,
                        has_evidence: false,
                        source: None,
                        reference: None,
                        review: None,
                    })?;
                }
            }
            Action::RemoveNote { id } => {
                let index = area
                    .records
                    .iter()
                    .position(|item| item.id == id && is_note(item))
                    .ok_or_else(|| Error::new("This note is no longer available."))?;
                area.records.remove(index);
            }
            Action::DismissAttention { id } => {
                let item = area
                    .records
                    .iter_mut()
                    .find(|item| item.id == id && item.kind == RecordKind::Attention)
                    .ok_or_else(|| Error::new("This attention request is no longer available."))?;
                item.outstanding = false;
            }
            Action::Clear => unreachable!(),
        }
        Ok(())
    })
}

fn is_note(item: &Record) -> bool {
    matches!(
        item.kind,
        RecordKind::Note | RecordKind::Question | RecordKind::Decision | RecordKind::Bookmark
    )
}

pub fn record_publication(
    data: &Path,
    workspace: &str,
    view: &ViewData,
    source: Option<Source>,
) -> Result<()> {
    save_publication(data, workspace, view, source, None)
}

/// A reference is issued only when the complete inspector snapshot is saved.
pub fn save_result(data: &Path, workspace: &str, view: &ViewData) -> Result<String> {
    let reference = core::new_id()?;
    save_publication(data, workspace, view, None, Some(reference.clone()))?;
    Ok(reference)
}

fn save_publication(
    data: &Path,
    workspace: &str,
    view: &ViewData,
    source: Option<Source>,
    reference: Option<String>,
) -> Result<()> {
    let title: String = view
        .title
        .chars()
        .filter(|ch| !ch.is_control())
        .take(160)
        .collect();
    let title = if title.trim().is_empty() {
        "Published result"
    } else {
        title.trim()
    };
    // The represented result is retained as shown; opening it doesn't re-run the source.
    let evidence = if view.text.len() <= EVIDENCE_LIMIT {
        let bytes = serde_json::value::to_raw_value(view)?;
        (bytes.get().len() <= EVIDENCE_LIMIT).then_some(bytes)
    } else {
        None
    };
    if reference.is_some() && evidence.is_none() {
        return Err(Error::new(
            "A saved result must fit in 8 KiB. Choose a smaller excerpt.",
        ));
    }
    record_entry(
        data,
        workspace,
        RecordKind::Publication,
        title,
        evidence,
        source,
        reference.map(RecordLink::Result),
    )
}

pub fn record_attention(
    data: &Path,
    workspace: &str,
    reason: &str,
    source: Option<Source>,
) -> Result<()> {
    record_attention_with_review(data, workspace, reason, source, None)
}

pub fn record_attention_with_review(
    data: &Path,
    workspace: &str,
    reason: &str,
    source: Option<Source>,
    review: Option<ReviewHandoff>,
) -> Result<()> {
    let reason = text(reason, 256)?;
    if reason.chars().any(char::is_control) {
        return Err(Error::new("Enter a single-line attention reason."));
    }
    record_entry(
        data,
        workspace,
        RecordKind::Attention,
        reason,
        None,
        source,
        review.map(RecordLink::Review),
    )
}

pub fn record_terminal_exit(data: &Path, workspace: &str, code: Option<u8>) -> Result<()> {
    let message = match code {
        Some(code) => format!("Terminal process exited with status {code}."),
        None => "Terminal process ended without a normal exit status.".into(),
    };
    record_entry(
        data,
        workspace,
        RecordKind::TerminalExit,
        &message,
        None,
        None,
        None,
    )
}

enum RecordLink {
    Result(String),
    Review(ReviewHandoff),
}

fn record_entry(
    data: &Path,
    workspace: &str,
    kind: RecordKind,
    text: &str,
    evidence: Option<Box<RawValue>>,
    source: Option<Source>,
    link: Option<RecordLink>,
) -> Result<()> {
    let workspace = workspace_key(workspace)?;
    let is_identifier =
        |value: &str| value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
    if let Some(source) = &source {
        if !is_identifier(&source.terminal)
            || source.receipt.as_deref().is_some_and(|receipt| {
                kind != RecordKind::Attention
                    || !is_identifier(receipt)
                    || receipt == source.terminal
            })
        {
            return Err(Error::new("Invalid Return source reference."));
        }
    }
    update(data, |store| {
        let id = store.next()?;
        let area = store.areas.entry(workspace.into()).or_default();
        let (reference, review) = match link {
            Some(RecordLink::Result(reference)) => (Some(reference), None),
            Some(RecordLink::Review(review)) => (None, Some(review)),
            None => (None, None),
        };
        area.append(Record {
            id,
            timestamp: timestamp(),
            kind,
            text: text.into(),
            outstanding: kind == RecordKind::Attention,
            has_evidence: evidence.is_some(),
            source,
            reference,
            review,
        })?;
        if let Some(evidence) = evidence {
            area.evidence.insert(id, evidence);
            if area.evidence.len() > EVIDENCE_COUNT {
                if let Some((old, _)) = area.evidence.pop_first() {
                    if let Some(item) = area.records.iter_mut().find(|item| item.id == old) {
                        item.has_evidence = false;
                    }
                }
            }
        }
        Ok(())
    })
}

pub fn evidence(data: &Path, workspace: &str, id: u64) -> Result<ViewData> {
    let workspace = workspace_key(workspace)?;
    let store = load(data)?;
    let evidence = store
        .areas
        .get(workspace)
        .and_then(|area| area.evidence.get(&id))
        .ok_or_else(|| Error::new("This result was not retained or is no longer available."))?;
    Ok(serde_json::from_str(evidence.get())?)
}

pub fn result(data: &Path, reference: &str) -> Result<ViewData> {
    saved_result(&load(data)?, reference, None)
}

fn saved_result(store: &Store, reference: &str, workspace: Option<&str>) -> Result<ViewData> {
    if reference.len() != 36
        || !reference.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Err(Error::new(
            "Expected a result reference from `kajo result save`.",
        ));
    }
    let evidence = find_saved_result(store, reference, workspace).ok_or_else(|| {
        Error::new("This result was not retained or is no longer available in this Kajo profile.")
    })?;
    Ok(serde_json::from_str(evidence.get())?)
}

fn find_saved_result<'a>(
    store: &'a Store,
    reference: &str,
    workspace: Option<&str>,
) -> Option<&'a RawValue> {
    store
        .areas
        .iter()
        .filter(|(root, _)| workspace.is_none_or(|workspace| root.as_str() == workspace))
        .find_map(|(_, area)| {
            let entry = area.records.iter().find(|entry| {
                entry.kind == RecordKind::Publication
                    && entry
                        .reference
                        .as_deref()
                        .is_some_and(|saved| saved.eq_ignore_ascii_case(reference))
            })?;
            area.evidence.get(&entry.id).map(Box::as_ref)
        })
}

pub fn review_view(
    data: &Path,
    workspace: &str,
    id: u64,
    action: ReviewAction,
) -> Result<ViewData> {
    let workspace = workspace_key(workspace)?;
    let store = load(data)?;
    let review = store
        .areas
        .get(workspace)
        .and_then(|area| {
            area.records
                .iter()
                .find(|record| record.id == id && record.kind == RecordKind::Attention)
        })
        .and_then(|record| record.review.as_ref())
        .ok_or_else(|| Error::new("This review handoff is no longer available."))?;
    match action {
        ReviewAction::Diff => core::worktree_changes(review.worktree()?),
        ReviewAction::Diagnostic => {
            let reference = review
                .diagnostic
                .as_deref()
                .ok_or_else(|| Error::new("No saved diagnostic was attached."))?;
            saved_result(&store, reference, Some(&review.worktree))
        }
    }
}
