use crate::{Error, Result};
use std::{
    env, fs,
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub struct Locations {
    pub data: PathBuf,
    pub runtime: PathBuf,
}

pub(crate) fn read_optional(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    let input = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(input) => input,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::new(format!("Read {}: {error}", path.display()))),
    };
    let info = input.metadata()?;
    if !info.is_file() || info.uid() != uid() {
        return Err(Error::new(format!(
            "Expected a user-owned file: {}",
            path.display()
        )));
    }
    let mut data = Vec::new();
    input.take((limit + 1) as u64).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(Error::new(format!("File is too large: {}", path.display())));
    }
    Ok(Some(data))
}

fn absolute_env(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

impl Locations {
    /// Check only a desktop launch, never a publication or an individual pane.
    /// All shells inherit the app environment. Keep the markers intact: this
    /// is launch hygiene, not evidence that an unmarked process is a person.
    pub fn check_desktop_launch() -> Result<()> {
        const MARKERS: &[&str] = &[
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_SESSION_ID",
            "CODEX_THREAD_ID",
            "CODEX_SESSION_ID",
            "PI_SESSION_ID",
            "PI_CODING_AGENT",
            "OPENCODE",
            "OPENCODE_SESSION_ID",
            "AI_AGENT",
            "TOIMIJA_SESSION",
            "TOIMIJA_RUN",
            "TOIMIJA_RUN_ID",
        ];
        let Some(marker) = MARKERS.iter().find(|name| env::var_os(name).is_some()) else {
            return Ok(());
        };
        if env::var_os("KAJO_DATA_DIR").is_some() {
            // An explicit profile must actually be separate, even when a
            // parent is a symlink or the filesystem ignores case.
            // Look up the account home when HOME is absent, only for this
            // comparison. Never treat an unknown default as proof of isolation.
            let account = env::home_dir().filter(|path| path.is_absolute());
            let default = Self::default_data_path(account)?;
            let data = Self::resolve()?.data;
            let metadata = fs::metadata(data)?;
            let shared = |path: PathBuf| -> Result<bool> {
                match fs::metadata(path) {
                    Ok(other) => Ok((metadata.dev(), metadata.ino()) == (other.dev(), other.ino())),
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(false)
                    }
                    Err(error) => Err(error.into()),
                }
            };
            let separate = !shared(default)?;
            #[cfg(target_os = "linux")]
            let separate = separate
                && !absolute_env("XDG_RUNTIME_DIR")
                    .map(|dir| shared(dir.join("kajo")))
                    .transpose()?
                    .unwrap_or(false);
            if separate {
                return Ok(());
            }
        }
        Err(Error::new(format!(
            "{marker} is set. Every shell in the shared Kajo desktop would inherit this agent environment. Open Kajo from your app launcher instead."
        )))
    }

    /// Where Kajo keeps its data, without creating or checking anything.
    pub fn data_path() -> Result<PathBuf> {
        if let Some(path) = env::var_os("KAJO_DATA_DIR") {
            let data = PathBuf::from(path);
            if !data.is_absolute() {
                return Err(Error::new("KAJO_DATA_DIR must be an absolute path."));
            }
            return Ok(data);
        }
        Self::default_data_path(absolute_env("HOME"))
    }

    fn default_data_path(user_dir: Option<PathBuf>) -> Result<PathBuf> {
        let user_dir =
            || user_dir.ok_or_else(|| Error::new("Kajo needs an absolute home directory."));
        #[cfg(target_os = "macos")]
        return Ok(user_dir()?.join("Library/Application Support/Kajo"));
        #[cfg(target_os = "linux")]
        return Ok(match absolute_env("XDG_DATA_HOME") {
            Some(path) => path,
            None => user_dir()?.join(".local/share"),
        }
        .join("kajo"));
    }

    pub fn resolve() -> Result<Self> {
        let data = Self::data_path()?;
        if env::var_os("KAJO_DATA_DIR").is_some() {
            private_dir(&data)?;
            return Ok(Self {
                runtime: data.clone(),
                data,
            });
        }
        if let Some(parent) = data.parent() {
            fs::create_dir_all(parent)?;
        }
        private_dir(&data)?;
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                runtime: data.clone(),
                data,
            })
        }
        #[cfg(target_os = "linux")]
        {
            let runtime = match absolute_env("XDG_RUNTIME_DIR") {
                Some(path) => {
                    check_private_dir(&path)?;
                    let path = path.join("kajo");
                    private_dir(&path)?;
                    path
                }
                None => data.clone(),
            };
            Ok(Self { data, runtime })
        }
    }

    pub fn workspace(&self) -> PathBuf {
        self.data.join("workspace.json")
    }
}

pub(crate) fn uid() -> u32 {
    // geteuid is infallible.
    unsafe { libc::geteuid() }
}

fn private_dir(path: &Path) -> Result<()> {
    if let Err(error) = fs::DirBuilder::new().mode(0o700).create(path) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(Error::new(format!(
                "Create Kajo directory {}: {error}",
                path.display()
            )));
        }
    }
    check_private_dir(path)
}

pub fn check_private_dir(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != uid() || info.mode() & 0o077 != 0 {
        return Err(Error::new(format!(
            "Kajo needs an owner-only directory: {}",
            path.display()
        )));
    }
    Ok(())
}
