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

fn home() -> Result<PathBuf> {
    absolute_env("HOME").ok_or_else(|| Error::new("Kajo needs an absolute home directory."))
}

impl Locations {
    pub fn resolve() -> Result<Self> {
        if let Some(path) = env::var_os("KAJO_DATA_DIR") {
            let data = PathBuf::from(path);
            if !data.is_absolute() {
                return Err(Error::new("KAJO_DATA_DIR must be an absolute path."));
            }
            private_dir(&data)?;
            return Ok(Self {
                runtime: data.clone(),
                data,
            });
        }
        #[cfg(target_os = "macos")]
        {
            let parent = home()?.join("Library/Application Support");
            fs::create_dir_all(&parent)?;
            let data = parent.join("Kajo");
            private_dir(&data)?;
            Ok(Self {
                runtime: data.clone(),
                data,
            })
        }
        #[cfg(target_os = "linux")]
        {
            let parent = match absolute_env("XDG_DATA_HOME") {
                Some(path) => path,
                None => home()?.join(".local/share"),
            };
            fs::create_dir_all(&parent)?;
            let data = parent.join("kajo");
            private_dir(&data)?;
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

pub(crate) fn check_private_dir(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != uid() || info.mode() & 0o077 != 0 {
        return Err(Error::new(format!(
            "Kajo needs an owner-only directory: {}",
            path.display()
        )));
    }
    Ok(())
}
