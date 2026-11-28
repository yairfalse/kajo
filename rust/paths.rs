use crate::{Error, Result};
use std::{
    env, fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

pub struct Locations {
    pub data: PathBuf,
    pub runtime: PathBuf,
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

pub fn open_terminal(directory: &Path) -> Result<()> {
    let directory = directory.canonicalize()?;
    if !directory.is_dir() {
        return Err(Error::new("The selected worktree is not a directory."));
    }
    #[cfg(target_os = "macos")]
    {
        let app = env::var_os("KAJO_TERMINAL").unwrap_or_else(|| "Terminal".into());
        let mut launch = Command::new("/usr/bin/open");
        launch.arg("-a").arg(&app);
        if app == "Ghostty" {
            launch
                .arg("-n")
                .arg("--args")
                .arg(format!("--working-directory={}", directory.display()));
        } else {
            launch.arg(&directory);
        }
        if !launch.status()?.success() {
            return Err(Error::new("macOS could not open the configured terminal."));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let candidates = [
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "kitty",
            "alacritty",
            "xterm",
            "ghostty",
        ];
        if let Some(terminal) = env::var_os("KAJO_TERMINAL") {
            let terminal = Path::new(&terminal);
            if !terminal.is_absolute()
                && (terminal.file_name().is_none() || terminal.components().count() != 1)
            {
                return Err(Error::new(
                    "KAJO_TERMINAL must be an executable name or an absolute path.",
                ));
            }
            return launch_linux(terminal, &directory).map_err(|error| {
                Error::new(format!("Could not open the configured terminal: {error}"))
            });
        }
        for name in candidates {
            match launch_linux(Path::new(name), &directory) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::new(
            "No supported terminal found. Set KAJO_TERMINAL to a terminal executable.",
        ))
    }
}

#[cfg(target_os = "linux")]
fn launch_linux(executable: &Path, directory: &Path) -> io::Result<()> {
    use std::process::Stdio;
    let mut command = Command::new(executable);
    match executable.file_name().and_then(|name| name.to_str()) {
        Some("gnome-terminal" | "xfce4-terminal" | "alacritty") => {
            command.arg("--working-directory").arg(directory);
        }
        Some("konsole") => {
            command.arg("--workdir").arg(directory);
        }
        Some("kitty") => {
            command.arg("--directory").arg(directory);
        }
        Some("ghostty") => {
            let mut argument = std::ffi::OsString::from("--working-directory=");
            argument.push(directory);
            command.arg(argument);
        }
        _ => {}
    }
    let mut child = command
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
