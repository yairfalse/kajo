use crate::{resolve_worktree, Error, Result, ViewData};
use serde::Deserialize;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const PREVIEW_LIMIT: usize = 128 * 1024;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolView {
    Ohjaa,
    Toimija,
    Vessa,
    Sykli,
}

impl ToolView {
    pub fn command(&self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Ohjaa => ("ohjaa", &["brief", "--knowledge-only"]),
            Self::Toimija => ("toimija", &["sessions"]),
            Self::Vessa => ("vessa", &["stats", "--period", "day"]),
            Self::Sykli => ("sykli", &["status"]),
        }
    }

    pub fn read(&self, executable: &Path, directory: &Path) -> Result<ViewData> {
        let (name, args) = self.command();
        if !executable.is_absolute()
            || executable.file_name().and_then(|name| name.to_str()) != Some(name)
        {
            return Err(Error::new("Could not identify the requested local tool."));
        }
        let directory = match self {
            Self::Vessa => directory.canonicalize()?,
            _ => PathBuf::from(resolve_worktree(directory)?),
        };
        let (mut input, output) = io::pipe()?;
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(&directory)
            .env("NO_COLOR", "1")
            .env("TERM", "dumb")
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output);
        let mut child = command.spawn()?;
        drop(command);
        let timeout = if matches!(self, Self::Vessa) { 45 } else { 10 };
        let deadline = Instant::now() + Duration::from_secs(timeout);
        let result = (|| {
            let mut bytes = Vec::new();
            let mut chunk = [0; 8192];
            let mut truncated = false;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(Error::new("The tool timed out."));
                }
                let mut descriptor = libc::pollfd {
                    fd: input.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // Poll only the read end of the pipe owned by this invocation.
                let ready =
                    unsafe { libc::poll(&mut descriptor, 1, remaining.as_millis().max(1) as i32) };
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
                let count = input.read(&mut chunk)?;
                if count == 0 {
                    break;
                }
                let keep = count.min(PREVIEW_LIMIT - bytes.len());
                bytes.extend_from_slice(&chunk[..keep]);
                if keep < count {
                    truncated = true;
                }
            }
            let exit = loop {
                if let Some(exit) = child.try_wait()? {
                    break exit;
                }
                if Instant::now() >= deadline {
                    return Err(Error::new("The tool timed out."));
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let code = exit
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "signal".into());
            let heading = if matches!(self, Self::Vessa) && exit.code() == Some(4) {
                "Partial coverage (exit 4)".into()
            } else {
                format!("Exit: {code}")
            };
            let text: String = String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
                .collect();
            let scope = if matches!(self, Self::Vessa) {
                "Local recorded usage, grouped by UTC day".into()
            } else {
                format!("Worktree: {}", directory.display())
            };
            Ok(ViewData {
                title: format!("{name} {}", args.join(" ")),
                text: format!(
                    "{scope}\n{heading}\n\n{text}{}",
                    if truncated {
                        "\n[Output truncated]"
                    } else {
                        ""
                    }
                ),
                tree: None,
            })
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }
}

pub fn preview_file(path: &Path, reference: Option<&str>) -> Result<ViewData> {
    if !path.is_absolute() {
        return Err(Error::new("Choose an absolute local path."));
    }
    let (resolved, line) = match reference {
        None => (path.canonicalize()?, None),
        Some(reference) => {
            let (name, line) = reference_parts(reference)?;
            let root = path.canonicalize()?;
            let relative = Path::new(name);
            if relative.is_absolute() {
                return Err(Error::new("Select a path relative to the tab’s worktree."));
            }
            let resolved = root.join(relative).canonicalize()?;
            if !resolved.starts_with(&root) {
                return Err(Error::new(
                    "This reference resolves outside the tab’s worktree.",
                ));
            }
            (resolved, line)
        }
    };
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
    if reference.is_some() {
        let root = path.canonicalize()?;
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
    let text = match line {
        Some(line) => {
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
    let title = match line {
        Some(line) => format!("{}:{line}", resolved.display()),
        None => resolved.display().to_string(),
    };
    Ok(ViewData {
        title,
        text,
        tree: None,
    })
}

fn reference_parts(reference: &str) -> Result<(&str, Option<usize>)> {
    let text = reference.trim();
    if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
        return Err(Error::new("Select a local path or path:line."));
    }
    let Some((name, number)) = text.rsplit_once(':') else {
        return Ok((text, None));
    };
    if number.is_empty() || !number.bytes().all(|value| value.is_ascii_digit()) {
        return Ok((text, None));
    }
    let line = number
        .parse::<usize>()
        .ok()
        .filter(|line| *line > 0)
        .ok_or_else(|| Error::new("Choose a positive line number."))?;
    if name.is_empty() {
        return Err(Error::new("Select a file path before its line number."));
    }
    Ok((name, Some(line)))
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
