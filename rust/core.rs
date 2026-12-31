use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::value::RawValue;
use std::{
    collections::HashMap,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub const OUTPUT_LIMIT: usize = 512 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest one inspection spends in Git, however many commands it runs.
pub const INSPECTION_TIMEOUT: Duration = Duration::from_secs(10);
pub const VERSION: u32 = 1;

#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The message with one full stop at its end. Some messages bring theirs.
    pub fn sentence(&self) -> String {
        format!("{}.", self.0.trim_end_matches('.'))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub repositories: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Workspace {
    pub version: u32,
    pub projects: Vec<Project>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            version: VERSION,
            projects: Vec::new(),
        }
    }
}

impl Workspace {
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(data) => {
                let workspace: Self = serde_json::from_slice(&data)?;
                workspace.validate()?;
                Ok(workspace)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.version != VERSION {
            return Err(Error::new("Unsupported workspace version."));
        }
        for project in &self.projects {
            if project.id.len() != 36
                || !project.id.bytes().enumerate().all(|(index, byte)| {
                    if [8, 13, 18, 23].contains(&index) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                })
            {
                return Err(Error::new("Invalid project ID in workspace."));
            }
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        save_json(path, self)
    }
}

pub(crate) fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    save_atomic(path, |output| {
        serde_json::to_writer_pretty(&mut *output, value)?;
        output.write_all(b"\n")?;
        Ok(())
    })
}

pub(crate) fn save_atomic(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    let temp = path.with_file_name(format!(".kajo-{}.tmp", new_id()?));
    let mut output = OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        write(&mut output)?;
        output.sync_all()?;
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

impl Workspace {
    pub fn add_project(&mut self, name: &str) -> Result<String> {
        let name = name.trim();
        if name.is_empty() || name.contains('\0') {
            return Err(Error::new("Enter a valid project name."));
        }
        let id = new_id()?;
        self.projects.push(Project {
            id: id.clone(),
            name: name.into(),
            repositories: Vec::new(),
        });
        Ok(id)
    }

    pub fn add_worktree(&mut self, project: &str, directory: &Path) -> Result<String> {
        let root = resolve_worktree(directory)?;
        self.register_worktree(project, &root)?;
        Ok(root)
    }

    pub fn register_worktree(&mut self, project: &str, path: &str) -> Result<()> {
        if !Path::new(path).is_absolute() || path.contains('\0') {
            return Err(Error::new("Choose an absolute, local worktree path."));
        }
        let project = self
            .projects
            .iter_mut()
            .find(|item| item.id.eq_ignore_ascii_case(project))
            .ok_or_else(|| Error::new("Select an existing project."))?;
        if !project.repositories.iter().any(|item| item == path) {
            project.repositories.push(path.into());
        }
        Ok(())
    }
}

pub fn resolve_worktree(directory: &Path) -> Result<String> {
    resolve_worktree_by(directory, Instant::now() + GIT_TIMEOUT)
}

pub(crate) fn resolve_worktree_by(directory: &Path, deadline: Instant) -> Result<String> {
    let root = git_by(directory, &["rev-parse", "--show-toplevel"], deadline)?;
    let path = root
        .text
        .strip_suffix('\n')
        .ok_or_else(|| Error::new("Git did not identify a worktree."))?;
    if root.truncated || !Path::new(path).is_absolute() || !root.utf8 {
        return Err(Error::new("Git did not identify a UTF-8 worktree path."));
    }
    Ok(path.into())
}

pub(crate) fn head_revision(directory: &Path) -> Result<String> {
    let result = git(directory, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let revision = result.text.trim();
    if !result.utf8 || result.truncated || !valid_revision(revision) {
        return Err(Error::new("Git did not report a complete revision."));
    }
    Ok(revision.into())
}

pub(crate) fn valid_revision(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentContext {
    pub worktree: String,
    pub branch: String,
}

pub fn agent_context(directory: &Path) -> Result<AgentContext> {
    let worktree = resolve_worktree(directory)?;
    let root = Path::new(&worktree);
    let branch = match git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
        Ok(branch) if branch.utf8 && !branch.truncated => branch.text.trim_end_matches('\n').into(),
        Ok(_) => {
            return Err(Error::new(
                "Could not identify the worktree's current branch.",
            ))
        }
        Err(_) => {
            let head = git(root, &["rev-parse", "--short", "HEAD"])?;
            format!("Detached HEAD ({})", head.text.trim_end_matches('\n'))
        }
    };
    Ok(AgentContext { worktree, branch })
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentTool {
    Codex,
    Claude,
}

impl AgentTool {
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
        }
    }

    pub fn launch_args(self, context: &AgentContext, task: &str) -> Result<Vec<String>> {
        let task = task.trim();
        if task.is_empty() || task.len() > 4096 || task.contains('\0') {
            return Err(Error::new("Enter an agent task of 1–4096 UTF-8 bytes."));
        }
        Ok(vec![
            "toimija".into(),
            "run".into(),
            format!("--scope={}", context.worktree),
            format!("--intent={}", task.lines().next().unwrap_or(task)),
            format!("--task={task}"),
            "--".into(),
            match self {
                Self::Codex => "codex",
                Self::Claude => "claude",
            }
            .into(),
        ])
    }
}

pub fn worktree_changes(directory: &Path) -> Result<ViewData> {
    let worktree = resolve_worktree(directory)?;
    let root = Path::new(&worktree);
    // Status and diff both hash working files through configured clean filters.
    crate::git_workbench::no_external_filters(root)?;
    let status = git(root, &["status", "--short", "--untracked-files=normal"])?;
    let unstaged = git(
        root,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--stat",
            "--patch",
            "--",
        ],
    )?;
    let staged = git(
        root,
        &[
            "diff",
            "--cached",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--stat",
            "--patch",
            "--",
        ],
    )?;
    let or_empty = |text: String| {
        if text.is_empty() {
            "(none)\n".into()
        } else {
            text
        }
    };
    Ok(ViewData {
        title: "Worktree changes".into(),
        text: format!("Worktree: {worktree}\n\nStatus (untracked contents not read)\n{}\nUnstaged changes\n{}\nStaged changes\n{}",
            or_empty(status.text), or_empty(unstaged.text), or_empty(staged.text)),
        tree: None,
    })
}

pub(crate) fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        use std::fmt::Write;
        if [4, 6, 8, 10].contains(&index) {
            id.push('-');
        }
        write!(id, "{byte:02X}").expect("writing to a String cannot fail");
    }
    Ok(id)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Selection {
    Commit,
    Path,
    Json,
    Log,
    Attention,
    Review,
    Saved,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    pub kind: Selection,
    pub value: String,
    pub directory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
}

impl Request {
    pub fn new(kind: Selection, value: String, directory: Option<String>) -> Self {
        Self {
            version: VERSION,
            kind,
            value,
            directory,
            pane: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ViewData {
    pub title: String,
    pub text: String,
    pub tree: Option<JsonNode>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JsonNode {
    pub key: String,
    pub value: String,
    pub children: Vec<JsonNode>,
}

/// An object's members in source order, repeated keys included. A map type
/// would sort them and keep only one value per key.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Collect;
        impl<'de> Visitor<'de> for Collect {
            type Value = Members<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Collect)
    }
}

impl JsonNode {
    fn build(key: String, value: &RawValue, budget: &mut usize, depth: usize) -> Result<Self> {
        if depth > 64 || *budget == 0 {
            return Err(Error::new(
                "JSON exceeds the inspector's size or depth limit.",
            ));
        }
        *budget -= 1;
        // Use validated source tokens for scalars so large numbers keep their
        // exact spelling without reserving any user-visible object key.
        let raw = value.get();
        let (value, children) = match raw.as_bytes().first() {
            Some(b'{') => {
                let Members(members) = serde_json::from_str(raw)?;
                let mut uses = HashMap::new();
                for (key, _) in &members {
                    *uses.entry(key.as_str()).or_insert(0) += 1;
                }
                // Parsers disagree on which repeated value wins, so show them all.
                let repeated: Vec<bool> = members
                    .iter()
                    .map(|(key, _)| uses[key.as_str()] > 1)
                    .collect();
                (
                    format!("Object ({})", members.len()),
                    members
                        .into_iter()
                        .zip(repeated)
                        .map(|((key, value), repeated)| {
                            let key = if repeated {
                                format!("{key} (duplicate key)")
                            } else {
                                key
                            };
                            Self::build(key, value, budget, depth + 1)
                        })
                        .collect::<Result<_>>()?,
                )
            }
            Some(b'[') => {
                let array: Vec<&RawValue> = serde_json::from_str(raw)?;
                (
                    format!("Array ({})", array.len()),
                    array
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| {
                            Self::build(index.to_string(), value, budget, depth + 1)
                        })
                        .collect::<Result<_>>()?,
                )
            }
            Some(b'"') => (serde_json::from_str(raw)?, Vec::new()),
            _ => (raw.into(), Vec::new()),
        };
        Ok(Self {
            key,
            value,
            children,
        })
    }
}

pub fn inspect(request: &Request) -> Result<ViewData> {
    if request.version != VERSION {
        return Err(Error::new("Unsupported protocol version."));
    }
    if request.value.len() > OUTPUT_LIMIT {
        return Err(Error::new("Selection is too large."));
    }
    match request.kind {
        Selection::Json => Ok(ViewData {
            title: "JSON".into(),
            text: String::new(),
            tree: Some(JsonNode::build(
                "$".into(),
                serde_json::from_str(&request.value)?,
                &mut 10_000,
                0,
            )?),
        }),
        Selection::Log => {
            if request.directory.is_some() {
                return Err(Error::new("A log does not take a directory."));
            }
            Ok(ViewData {
                title: "Log".into(),
                text: log_text(&request.value),
                tree: None,
            })
        }
        Selection::Commit => inspect_commit(request),
        Selection::Path => inspect_path(request),
        Selection::Attention | Selection::Review => {
            Err(Error::new("Attention is separate from inspection."))
        }
        Selection::Saved => {
            if request.directory.is_some() || request.pane.is_some() {
                return Err(Error::new("A saved result needs only its reference."));
            }
            crate::context::result(&crate::Locations::resolve()?.data, &request.value)
        }
    }
}

// Logs are plain text. Some tools force ANSI colours even on a pipe.
fn log_text(value: &str) -> String {
    let mut text = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.next_if_eq(&'[').is_some() {
            while chars.next_if(|c| (' '..='?').contains(c)).is_some() {}
            chars.next_if(|c| ('@'..='~').contains(c));
        } else if !ch.is_control() || matches!(ch, '\n' | '\t') {
            text.push(ch);
        }
    }
    if text.is_empty() {
        return "[No output]".into();
    }
    text
}

fn directory(request: &Request, message: &str) -> Result<PathBuf> {
    request
        .directory
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Error::new(message))
}

/// The full ID of the one commit `hash` abbreviates in the repository at
/// `directory`. `hash` is read only as the digits of an object ID: a branch
/// or tag of that name, or any other revision, is never resolved.
pub fn resolve_commit(directory: &Path, hash: &str) -> Result<String> {
    resolve_commit_by(directory, hash, Instant::now() + INSPECTION_TIMEOUT)
}

fn resolve_commit_by(dir: &Path, hash: &str, deadline: Instant) -> Result<String> {
    let hash = hash.trim();
    if !(7..=64).contains(&hash.len()) || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::new(
            "Select a hexadecimal commit ID (at least seven digits).",
        ));
    }
    let result = git_by(
        dir,
        &[
            "rev-parse",
            &format!("--disambiguate={}", hash.to_ascii_lowercase()),
        ],
        deadline,
    )?;
    let oid = result.text.trim_end_matches('\n');
    if ![40, 64].contains(&oid.len()) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::new(
            "No unique Git object matches this ID in the selected repository.",
        ));
    }
    if git_by(dir, &["cat-file", "-t", oid], deadline)?.text != "commit\n" {
        return Err(Error::new("The selected object is not a Git commit."));
    }
    Ok(oid.to_string())
}

fn inspect_commit(request: &Request) -> Result<ViewData> {
    let deadline = Instant::now() + INSPECTION_TIMEOUT;
    let dir = directory(request, "Choose the repository containing the commit.")?;
    let oid = &resolve_commit_by(&dir, &request.value, deadline)?;
    let show = git_by(
        &dir,
        &[
            "show",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-notes",
            "--no-show-signature",
            "--decorate=short",
            "--format=%H%d%nAuthor: %an <%ae>%nDate: %aI%nParents: %P%n%n%s%n%b",
            "--diff-merges=first-parent",
            "--stat",
            "--patch",
            oid,
            "--",
        ],
        deadline,
    )?;
    Ok(ViewData {
        title: format!("Commit {oid}"),
        text: format!("Repository context: {}\n\n{}", dir.display(), show.text),
        tree: None,
    })
}

fn inspect_path(request: &Request) -> Result<ViewData> {
    let value = request.value.trim_matches(['\r', '\n']);
    if value.is_empty() || value.contains('\0') {
        return Err(Error::new("Select a valid path."));
    }
    let path = Path::new(value);
    let resolved = if path.is_absolute() {
        path.canonicalize()?
    } else {
        directory(request, "Relative paths need an explicit local directory.")?
            .join(path)
            .canonicalize()?
    };
    let meta = resolved.metadata()?;
    let kind = if meta.is_file() {
        "Regular file"
    } else if meta.is_dir() {
        "Directory"
    } else {
        "Other"
    };
    Ok(ViewData {
        title: "Path".into(),
        text: format!(
            "{}\n\nType: {kind}\nSize in bytes: {}",
            resolved.display(),
            meta.len()
        ),
        tree: None,
    })
}

struct GitOutput {
    text: String,
    truncated: bool,
    utf8: bool,
}

pub(crate) fn git_command(directory: &Path) -> Result<Command> {
    if !directory.is_absolute() {
        return Err(Error::new("Git needs an absolute worktree path."));
    }
    let mut command = Command::new("/usr/bin/git");
    command
        .args([
            "--no-pager",
            "--no-replace-objects",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-C",
        ])
        .arg(directory);
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    Ok(command)
}

fn git(directory: &Path, args: &[&str]) -> Result<GitOutput> {
    git_by(directory, args, Instant::now() + GIT_TIMEOUT)
}

fn git_by(directory: &Path, args: &[&str], deadline: Instant) -> Result<GitOutput> {
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .min(GIT_TIMEOUT);
    if timeout.is_zero() {
        return Err(Error::new(
            "Git did not finish within the inspection time limit.",
        ));
    }
    let mut command = git_command(directory)?;
    let output = crate::process::run(command.args(args), &[], OUTPUT_LIMIT, timeout, None, false)
        .map_err(|error| Error::new(format!("Git: {error}")))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let utf8 = matches!(text, std::borrow::Cow::Borrowed(_));
    let mut text = text.into_owned();
    if !output.truncated && !output.status.success() {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        return Err(Error::new(if !diagnostic.trim().is_empty() {
            diagnostic.trim().into()
        } else if text.is_empty() {
            "Git could not resolve the selection.".into()
        } else {
            text
        }));
    }
    if output.truncated {
        text.push_str("\n\n[Output truncated]\n");
    }
    Ok(GitOutput {
        text,
        truncated: output.truncated,
        utf8,
    })
}
