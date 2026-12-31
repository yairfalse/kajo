use crate::{resolve_worktree, Error, Result, ViewData};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) const PREVIEW_LIMIT: usize = 128 * 1024;
/// Lines of Toimija's stderr shown beside its session report.
const STDERR_LINES: usize = 20;

/// A tool whose text report the Workflow plugin shows, with its exit code:
/// both tools exit 4 when they could see only part of what they report.
#[derive(Clone, Copy)]
pub enum ToolView {
    Ohjaa,
    Vessa,
}

impl ToolView {
    pub fn command(&self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Ohjaa => ("ohjaa", &["brief", "--knowledge-only"]),
            Self::Vessa => ("vessa", &["stats", "--period", "day"]),
        }
    }

    /// Run the tool in `directory`, in the caller's process group: the
    /// Workflow plugin's, which Kajo stops as one at its deadline.
    /// The report, the tool's exit code, and whether Kajo cut its output or
    /// its messages.
    pub fn read(
        &self,
        executable: &Path,
        directory: &Path,
    ) -> Result<(ViewData, Option<i32>, bool)> {
        let (name, args) = self.command();
        if !executable.is_absolute()
            || executable.file_name().and_then(|name| name.to_str()) != Some(name)
        {
            return Err(Error::new("Could not identify the requested local tool."));
        }
        let directory = match self {
            Self::Vessa => directory.canonicalize()?,
            Self::Ohjaa => PathBuf::from(resolve_worktree(directory)?),
        };
        // Vessa prints the oldest day first; keep the newest when it is long.
        let keep = if matches!(self, Self::Vessa) {
            Keep::Last
        } else {
            Keep::First
        };
        let output = capture(
            executable,
            args,
            &directory,
            keep,
            PREVIEW_LIMIT,
            Watch::Caller,
        )?;
        let code = exit_label(output.code);
        let heading = format!("Exit: {code}");
        let scope = if matches!(self, Self::Vessa) {
            "Local recorded usage, grouped by UTC day".into()
        } else {
            format!("Worktree: {}", directory.display())
        };
        // What the tool said on stderr (warnings, errors) comes first and whole;
        // only its report on stdout is cut.
        let mut text = format!("{scope}\n{heading}\n\n");
        let messages = plain_output(&output.stderr);
        if !messages.trim().is_empty() {
            text.push_str(messages.trim_end());
            text.push('\n');
            if output.stderr_truncated {
                text.push_str("[Messages truncated]\n");
            }
            text.push('\n');
        }
        let body = plain_output(&output.stdout);
        match (output.truncated, keep) {
            (false, _) => text.push_str(&body),
            (true, Keep::First) => text.push_str(&format!("{body}\n[Output truncated]")),
            (true, Keep::Last) if output.line_cut => text.push_str(&format!(
                "[Earlier output cut: showing the last {} KiB, from inside its last line]\n…{body}",
                PREVIEW_LIMIT / 1024
            )),
            (true, Keep::Last) => text.push_str(&format!(
                "[Earlier output cut: showing the last {} KiB]\n{body}",
                PREVIEW_LIMIT / 1024
            )),
        }
        let view = ViewData {
            title: format!("{name} {}", args.join(" ")),
            text,
            tree: None,
        };
        let cut = output.truncated || output.stderr_truncated;
        Ok((view, output.code, cut))
    }
}

fn exit_label(code: Option<i32>) -> String {
    code.map_or_else(|| "signal".into(), |code| code.to_string())
}

fn plain_output(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

/// Which end of a long output to keep.
#[derive(Clone, Copy)]
pub(crate) enum Keep {
    First,
    /// The last `PREVIEW_LIMIT` bytes, from the first whole line in them.
    Last,
}

pub(crate) struct ToolOutput {
    pub(crate) stdout: Vec<u8>,
    pub(crate) truncated: bool,
    /// The kept stdout starts inside its last line, which alone was too long.
    line_cut: bool,
    pub(crate) stderr: Vec<u8>,
    pub(crate) stderr_truncated: bool,
    pub(crate) code: Option<i32>,
}

/// One output stream, kept within `limit` bytes.
struct Stream {
    bytes: Vec<u8>,
    truncated: bool,
    keep: Keep,
    limit: usize,
}

impl Stream {
    fn new(keep: Keep, limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            truncated: false,
            keep,
            limit,
        }
    }

    fn take(&mut self, chunk: &[u8]) {
        match self.keep {
            Keep::First => {
                let kept = chunk.len().min(self.limit - self.bytes.len());
                self.bytes.extend_from_slice(&chunk[..kept]);
                self.truncated |= kept < chunk.len();
            }
            Keep::Last => {
                self.bytes.extend_from_slice(chunk);
                // Drop in batches, keeping one byte before the tail so
                // finish can distinguish a whole line from a cut one.
                if self.bytes.len() > 2 * self.limit {
                    self.bytes.drain(..self.bytes.len() - self.limit - 1);
                }
            }
        }
    }

    /// The kept bytes, whether any were cut, and whether they start inside
    /// a line.
    fn finish(mut self) -> (Vec<u8>, bool, bool) {
        let mut line_cut = false;
        if matches!(self.keep, Keep::Last) && self.bytes.len() > self.limit {
            let cut = self.bytes.len() - self.limit;
            let whole_line = self.bytes[cut - 1] == b'\n';
            self.bytes.drain(..cut);
            self.truncated = true;
            if !whole_line {
                match self.bytes.iter().position(|&byte| byte == b'\n') {
                    // Start on a whole line rather than in the middle of one.
                    Some(newline) if newline + 1 < self.bytes.len() => {
                        self.bytes.drain(..=newline);
                    }
                    // The newest line alone fills the limit: keep its end,
                    // from a whole character.
                    _ => {
                        let start = self.bytes.iter().position(|&byte| byte & 0xC0 != 0x80);
                        self.bytes.drain(..start.unwrap_or(0));
                        line_cut = true;
                    }
                }
            }
        }
        (self.bytes, self.truncated, line_cut)
    }
}

/// Drain the producer before publishing. Only the end of the stream is
/// retained, even for one unterminated line much larger than the socket.
pub fn log_tail(mut input: impl Read) -> io::Result<String> {
    let mut stream = Stream::new(Keep::Last, PREVIEW_LIMIT);
    let mut chunk = [0; 32 * 1024];
    loop {
        match input.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => stream.take(&chunk[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    // Progress reports often end with CR alone. Mark their boundaries
    // before finish discards a partial line, without shifting the byte cap.
    for i in 0..stream.bytes.len() {
        if stream.bytes[i] == b'\r' && stream.bytes.get(i + 1) != Some(&b'\n') {
            stream.bytes[i] = b'\n';
        }
    }
    let (bytes, truncated, partial) = stream.finish();
    let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    // A final newline terminates the last line; it doesn't add an empty one.
    let start = text
        .strip_suffix('\n')
        .unwrap_or(&text)
        .rmatch_indices('\n')
        .nth(19)
        .map_or(0, |(at, _)| at + 1);
    let mut tail = String::new();
    if truncated || start > 0 {
        tail.push_str("[Earlier output omitted]\n");
        if partial && start == 0 {
            tail.push('…');
        }
    }
    tail.push_str(&text[start..]);
    Ok(tail)
}

/// Who stops a tool that runs too long.
#[derive(Clone, Copy)]
pub(crate) enum Watch {
    /// Whoever runs the caller: the tool stays in the caller's process
    /// group, which Kajo's plugin host, or a terminal, stops as one.
    Caller,
    /// This call: the tool leads a process group of its own, stopped whole
    /// at the deadline with everything the tool started.
    Until(Instant),
}

/// Run a tool to read what it says: plain text, without colours.
pub(crate) fn capture(
    executable: &Path,
    args: &[&str],
    directory: &Path,
    keep: Keep,
    limit: usize,
    watch: Watch,
) -> Result<ToolOutput> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(directory)
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        // A tool that runs Git reads the repository as Kajo's own Git does
        // (`--no-replace-objects`): never through replacement refs.
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    run(command, keep, limit, watch)
}

/// Run `command`, keeping at most `limit` bytes of its stdout as `keep` says
/// and the first `PREVIEW_LIMIT` bytes of its stderr.
pub(crate) fn run(
    mut command: Command,
    keep: Keep,
    limit: usize,
    watch: Watch,
) -> Result<ToolOutput> {
    let (out_read, out_write) = io::pipe()?;
    let (err_read, err_write) = io::pipe()?;
    command
        .stdin(Stdio::null())
        .stdout(out_write)
        .stderr(err_write);
    let deadline = match watch {
        Watch::Caller => None,
        Watch::Until(deadline) => {
            command.process_group(0);
            Some(deadline)
        }
    };
    let mut child = command.spawn()?;
    // Close this process's write ends so each pipe ends with the tool.
    drop(command);
    let result = (|| {
        let mut readers = [Some(out_read), Some(err_read)];
        let mut streams = [
            Stream::new(keep, limit),
            Stream::new(Keep::First, PREVIEW_LIMIT),
        ];
        let mut chunk = [0; 8192];
        while readers.iter().any(Option::is_some) {
            // Milliseconds to wait for output; -1 waits for as long as it takes.
            let wait = match deadline {
                None => -1,
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(Error::new("The tool timed out."));
                    }
                    remaining.as_millis().clamp(1, i32::MAX as u128) as i32
                }
            };
            let mut descriptors = readers.each_ref().map(|reader| libc::pollfd {
                fd: reader.as_ref().map_or(-1, |reader| reader.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            });
            // Poll only the read ends of the pipes owned by this invocation.
            let ready =
                unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, wait) };
            if ready == 0 {
                return Err(Error::new("The tool timed out."));
            }
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            for (index, descriptor) in descriptors.iter().enumerate() {
                if descriptor.revents == 0 {
                    continue;
                }
                let Some(reader) = readers[index].as_mut() else {
                    continue;
                };
                match reader.read(&mut chunk)? {
                    0 => readers[index] = None,
                    count => streams[index].take(&chunk[..count]),
                }
            }
        }
        let exit = loop {
            let Some(deadline) = deadline else {
                break child.wait()?;
            };
            if let Some(exit) = child.try_wait()? {
                break exit;
            }
            if Instant::now() >= deadline {
                return Err(Error::new("The tool timed out."));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let [stdout, stderr] = streams;
        let (stdout, truncated, line_cut) = stdout.finish();
        let (stderr, stderr_truncated, _) = stderr.finish();
        Ok(ToolOutput {
            stdout,
            truncated,
            line_cut,
            stderr,
            stderr_truncated,
            code: exit.code(),
        })
    })();
    if result.is_err() {
        if deadline.is_some() {
            // The tool leads a process group with its PID; no unrelated
            // process is targeted. Give Git and the like a moment to remove
            // lockfiles.
            let group = -(child.id() as libc::pid_t);
            unsafe { libc::kill(group, libc::SIGTERM) };
            std::thread::sleep(Duration::from_millis(50));
            unsafe { libc::kill(group, libc::SIGKILL) };
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[derive(Debug, Deserialize, Serialize)]
pub struct WorkSession {
    pub id: String,
    pub pid: i32,
    pub agent: Vec<String>,
    pub worktree: String,
    pub branch: Option<String>,
    pub intent: Option<String>,
    pub scope: Vec<String>,
    pub started_at: u64,
    /// The system's record of when `pid` started. Toimija leaves out a session whose `pid`
    /// started at another time; one without this record it cannot tell from its successor.
    #[serde(default, skip_serializing)]
    pub pid_start: Option<u64>,
    pub liveness: String,
    pub pid_check: String,
}

#[derive(Default, Serialize)]
pub struct WorkSessions {
    pub sessions: Vec<WorkSession>,
    pub notices: Vec<String>,
    pub partial: bool,
}

#[derive(Deserialize)]
struct SourceSessions {
    sessions: Vec<WorkSession>,
    /// The clone's other worktrees, and sessions started outside any
    /// repository whose scope names it. Toimija omits the key when empty;
    /// read leniently so a broken list loses only itself.
    #[serde(default = "no_sessions")]
    elsewhere: serde_json::Value,
    warnings: Vec<SourceWarning>,
    coverage: SourceCoverage,
}

fn no_sessions() -> serde_json::Value {
    serde_json::Value::Array(Vec::new())
}

/// The sessions of an `elsewhere` list that parse, and why any could not.
fn sessions_elsewhere(list: serde_json::Value) -> (Vec<WorkSession>, Option<String>) {
    let serde_json::Value::Array(items) = list else {
        let why = "Toimija gave no readable list of sessions in other worktrees or naming this one in scope";
        return (Vec::new(), Some(why.into()));
    };
    let total = items.len();
    let rows: Vec<WorkSession> = items
        .into_iter()
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect();
    let lost = total - rows.len();
    let why = (lost > 0).then(|| {
        format!("{lost} of Toimija's sessions in other worktrees or naming this one in scope could not be read")
    });
    (rows, why)
}

#[derive(Deserialize)]
struct SourceWarning {
    message: String,
}

#[derive(Deserialize)]
struct SourceCoverage {
    status: String,
    reason: Option<String>,
}

pub fn work_sessions(executable: &Path, worktrees: &[String]) -> Result<WorkSessions> {
    if !executable.is_absolute()
        || executable.file_name().and_then(|name| name.to_str()) != Some("toimija")
    {
        return Err(Error::new(
            "Could not identify the local Toimija executable.",
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut result = WorkSessions::default();
    let mut scanned = HashSet::new();
    let mut seen = HashSet::new();
    for worktree in worktrees {
        if Instant::now() >= deadline {
            result.partial = true;
            result.notices.push(
                "Other worktrees were not checked before the session lookup timed out.".into(),
            );
            break;
        }
        let report = (|| {
            let directory = resolve_worktree(Path::new(worktree))?;
            if !scanned.insert(directory.clone()) {
                return Ok(None);
            }
            let output = capture(
                executable,
                &["sessions", "--json"],
                Path::new(&directory),
                Keep::First,
                PREVIEW_LIMIT,
                // In the app, nothing else would stop what toimija starts.
                Watch::Until(deadline),
            )?;
            if output.truncated {
                return Err(Error::new(
                    "Toimija output exceeded the session report limit.",
                ));
            }
            if !matches!(output.code, Some(0 | 4)) {
                let said = match plain_output(&output.stderr).trim() {
                    "" => plain_output(&output.stdout).trim().to_string(),
                    said => said.to_string(),
                };
                return Err(Error::new(format!(
                    "Toimija exited with {}: {said}",
                    exit_label(output.code)
                )));
            }
            let report: SourceSessions =
                serde_json::from_slice(&output.stdout).map_err(|error| {
                    Error::new(format!(
                        "Toimija returned an invalid session report (exit {}): {error}",
                        exit_label(output.code)
                    ))
                })?;
            Ok(Some((report, output.code, plain_output(&output.stderr))))
        })();
        match report {
            Ok(Some((report, code, said))) => {
                if report.coverage.status != "available" || code == Some(4) {
                    result.partial = true;
                    let reason = report
                        .coverage
                        .reason
                        .as_deref()
                        .unwrap_or("Coverage may be incomplete.");
                    result
                        .notices
                        .push(format!("{worktree}: {reason} (exit {})", exit_label(code)));
                }
                result.notices.extend(
                    report
                        .warnings
                        .into_iter()
                        .map(|warning| format!("{worktree}: {}", warning.message)),
                );
                // What toimija wrote on stderr beside a usable report.
                let lines: Vec<&str> = said
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect();
                result.notices.extend(
                    lines
                        .iter()
                        .take(STDERR_LINES)
                        .map(|line| format!("{worktree}: {line}")),
                );
                if lines.len() > STDERR_LINES {
                    result.notices.push(format!(
                        "{worktree}: {} more lines from Toimija's stderr not shown",
                        lines.len() - STDERR_LINES
                    ));
                }
                let (elsewhere, unread) = sessions_elsewhere(report.elsewhere);
                if let Some(why) = unread {
                    result.partial = true;
                    result.notices.push(format!("{worktree}: {why}."));
                }
                let rows = report.sessions.into_iter().chain(elsewhere);
                result.sessions.extend(rows.filter_map(|mut row| {
                    // The launcher name is enough; do not forward its arguments.
                    row.agent.truncate(1);
                    seen.insert(row.id.clone()).then_some(row)
                }));
            }
            Ok(None) => {}
            Err(error) => {
                result.partial = true;
                result.notices.push(format!("{worktree}: {error}"));
            }
        }
    }
    result.sessions.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(result)
}

pub fn preview_file(path: &Path, reference: Option<&str>) -> Result<ViewData> {
    match reference {
        None => preview(path, None, None),
        Some(reference) => {
            let (name, location) = reference_parts(reference)?;
            preview_reference(path, path, name, location)
        }
    }
}

/// Keep the exact diagnostic and source as the publisher saw them. The
/// existing worktree preview confines the read and marks the selected line.
pub fn diagnostic(
    worktree: &Path,
    directory: &Path,
    reference: &str,
    message: &str,
) -> Result<ViewData> {
    if message.trim().is_empty() || message.len() > 1024 || message.chars().any(char::is_control) {
        return Err(Error::new(
            "Enter a single-line diagnostic of at most 1024 bytes.",
        ));
    }
    let (name, location) = reference_parts(reference)?;
    if location.is_none() {
        return Err(Error::new(
            "Enter a relative path and line, such as src/lib.rs:42.",
        ));
    }
    let mut view = preview_reference(worktree, directory, name, location)?;
    view.text = format!(
        "Published diagnostic: {}\nSaved source excerpt:\n\n{}",
        message.trim(),
        view.text
    );
    Ok(view)
}

fn preview_reference(
    root: &Path,
    directory: &Path,
    name: &str,
    location: Option<Location>,
) -> Result<ViewData> {
    if Path::new(name).is_absolute() {
        return Err(Error::new("Select a relative path inside the worktree."));
    }
    preview(&directory.join(name), Some(root), location)
}

pub(crate) fn preview_path(path: &Path, root: Option<&Path>) -> Result<ViewData> {
    preview(path, root, None)
}

type Location = (usize, Option<usize>);

fn preview(path: &Path, root: Option<&Path>, location: Option<Location>) -> Result<ViewData> {
    if !path.is_absolute() {
        return Err(Error::new("Choose an absolute local path."));
    }
    let root = root.map(Path::canonicalize).transpose()?;
    let resolved = path.canonicalize()?;
    if root
        .as_ref()
        .is_some_and(|root| !resolved.starts_with(root))
    {
        return Err(Error::new(
            "This reference resolves outside the tab’s worktree.",
        ));
    }
    if !fs::symlink_metadata(&resolved)?.is_file() {
        return Err(Error::new("Choose a regular text file."));
    }
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&resolved)?;
    let stat = input.metadata()?;
    if !stat.is_file() || stat.len() > PREVIEW_LIMIT as u64 {
        return Err(Error::new(
            "Preview needs a regular file of at most 128 KiB. Open it in your editor instead.",
        ));
    }
    if let Some(root) = root {
        let opened = opened_path(&input)?;
        if !opened.starts_with(root) || opened != resolved {
            return Err(Error::new(
                "The file changed while resolving the reference.",
            ));
        }
    }
    let mut data = Vec::new();
    input
        .take((PREVIEW_LIMIT + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > PREVIEW_LIMIT || data.contains(&0) {
        return Err(Error::new("This file is too large or is not plain text."));
    }
    let text = String::from_utf8(data).map_err(|_| Error::new("Preview supports UTF-8 text."))?;
    let text = match location {
        Some((line, _)) => {
            let start = line.saturating_sub(13);
            if text.lines().nth(line - 1).is_none() {
                return Err(Error::new("That line does not exist in the file."));
            }
            text.lines()
                .enumerate()
                .skip(start)
                .take(25)
                .map(|(index, text)| {
                    let mark = if index + 1 == line { '>' } else { ' ' };
                    format!("{mark} {:>5}  {text}", index + 1)
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        None => text,
    };
    let title = match location {
        Some((line, Some(column))) => format!("{}:{line}:{column}", resolved.display()),
        Some((line, None)) => format!("{}:{line}", resolved.display()),
        None => resolved.display().to_string(),
    };
    Ok(ViewData {
        title,
        text,
        tree: None,
    })
}

fn reference_parts(reference: &str) -> Result<(&str, Option<Location>)> {
    let text = reference.trim();
    if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
        return Err(Error::new(
            "Select a local path, path:line, or path:line:column.",
        ));
    }
    let Some((prefix, last)) = text.rsplit_once(':') else {
        return Ok((text, None));
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|value| value.is_ascii_digit());
    if !digits(last) {
        return Ok((text, None));
    }
    let parse = |part: &str, error: &str| {
        part.parse::<usize>()
            .ok()
            .filter(|number| *number > 0)
            .ok_or_else(|| Error::new(error))
    };
    let (name, line, column) = match prefix.rsplit_once(':') {
        Some((name, line)) if digits(line) => (
            name,
            line,
            Some(parse(last, "Choose a positive column number.")?),
        ),
        _ => (prefix, last, None),
    };
    let line = parse(line, "Choose a positive line number.")?;
    if name.is_empty() {
        return Err(Error::new("Select a file path before its line number."));
    }
    Ok((name, Some((line, column))))
}

fn opened_path(input: &fs::File) -> Result<PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")]
    return Ok(fs::read_link(format!(
        "/proc/self/fd/{}",
        input.as_raw_fd()
    ))?);
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::{CStr, OsStr},
            os::unix::ffi::OsStrExt,
        };
        let mut buffer = [0 as libc::c_char; libc::MAXPATHLEN as usize];
        // F_GETPATH writes a terminated path into a buffer of at least MAXPATHLEN bytes.
        if unsafe { libc::fcntl(input.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let name = unsafe { CStr::from_ptr(buffer.as_ptr()) };
        Ok(PathBuf::from(OsStr::from_bytes(name.to_bytes())))
    }
}
