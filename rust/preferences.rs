use crate::{core::save_json, paths::read_optional, Error, Result};
use serde::{Deserialize, Serialize};
use std::{ffi::CString, io::Write, path::Path};

pub const FILE: &str = "preferences.json";
const VERSION: u32 = 1;
const MAX_BYTES: usize = 16 * 1024;
const DEFAULT_SCROLLBACK: u32 = if cfg!(target_os = "macos") {
    500
} else {
    10_000
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Kajo,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cursor {
    #[default]
    System,
    Block,
    Bar,
    Underline,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub foreground: Option<String>,
    pub background: Option<String>,
    pub selection: Option<String>,
    pub ansi: Option<[String; 16]>,
}

pub fn rgb(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub font_family: Option<String>,
    pub font_size: f64,
    pub line_spacing: f64,
    pub theme: Theme,
    pub cursor: Cursor,
    pub colors: Option<Colors>,
    pub scrollback_lines: u32,
    pub shell: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    terminal: Preferences,
}

impl File {
    fn new(terminal: Preferences) -> Self {
        Self {
            version: VERSION,
            terminal,
        }
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        let file: Self = serde_json::from_slice(bytes)
            .map_err(|error| Error::new(format!("Cannot read {FILE}: {error}")))?;
        if file.version != VERSION {
            return Err(Error::new(format!("Unsupported {FILE} version.")));
        }
        file.terminal.validate()?;
        Ok(file)
    }
}

/// A validated transfer with no source-machine shell command.
pub struct PortablePreferences(File);

impl PortablePreferences {
    pub fn from_local(data: &Path) -> Result<Self> {
        let mut terminal = Preferences::load(data)?;
        terminal.shell = None;
        Ok(Self(File::new(terminal)))
    }

    pub fn read(path: &Path) -> Result<Self> {
        let bytes = read_optional(path, MAX_BYTES)?
            .ok_or_else(|| Error::new(format!("Preferences file not found: {}", path.display())))?;
        let file = File::parse(&bytes)?;
        if file.terminal.shell.is_some() {
            return Err(Error::new(
                "Portable preferences cannot set a shell. Remove the shell field or set it to null.",
            ));
        }
        Ok(Self(file))
    }

    pub fn write(&self, mut output: impl Write) -> Result<()> {
        serde_json::to_writer_pretty(&mut output, &self.0)?;
        output.write_all(b"\n")?;
        output.flush()?;
        Ok(())
    }

    pub fn apply(mut self, data: &Path) -> Result<()> {
        // Like a desktop save, refuse to overwrite an invalid local file.
        // The local shell isn't being changed, even if it has disappeared.
        self.0.terminal.shell = Preferences::load(data)?.shell;
        save_json(&data.join(FILE), &self.0)
    }
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            font_family: None,
            font_size: 13.0,
            line_spacing: 1.0,
            theme: Theme::Kajo,
            cursor: Cursor::System,
            colors: None,
            scrollback_lines: DEFAULT_SCROLLBACK,
            shell: None,
        }
    }
}

impl Preferences {
    pub fn validate(&self) -> Result<()> {
        if let Some(family) = self.font_family.as_deref() {
            if family.trim().is_empty()
                || family.len() > 256
                || family.chars().any(char::is_control)
            {
                return Err(Error::new("Enter a font family name of 1–256 UTF-8 bytes."));
            }
        }
        if !(8.0..=48.0).contains(&self.font_size) {
            return Err(Error::new("Choose a font size from 8 to 48 points."));
        }
        if !(1.0..=1.5).contains(&self.line_spacing) {
            return Err(Error::new("Choose a line spacing from 1.0 to 1.5."));
        }
        if self.scrollback_lines > 100_000 {
            return Err(Error::new("Choose between 0 and 100,000 scrollback lines."));
        }
        if let Some(colors) = self.colors.as_ref() {
            for value in [&colors.foreground, &colors.background, &colors.selection]
                .into_iter()
                .flatten()
                .chain(colors.ansi.iter().flatten())
            {
                if rgb(value).is_none() {
                    return Err(Error::new("Enter terminal colors as #RRGGBB."));
                }
            }
        }
        if let Some(shell) = self.shell.as_deref() {
            if !Path::new(shell).is_absolute()
                || shell.len() > 4096
                || shell.chars().any(char::is_control)
            {
                return Err(Error::new("Use an absolute path to a shell executable."));
            }
        }
        Ok(())
    }

    /// The configured shell is a local command. Saving the file does not
    /// run it; the desktop only uses it to start a requested shell.
    pub fn validate_shell(&self) -> Result<()> {
        self.validate()?;
        if let Some(shell) = self.shell.as_deref() {
            let path = CString::new(shell).map_err(|_| Error::new("Invalid shell path."))?;
            if !Path::new(shell).is_file()
                || unsafe { libc::access(path.as_ptr(), libc::X_OK) } != 0
            {
                return Err(Error::new(
                    "The configured shell is missing or is not executable.",
                ));
            }
        }
        Ok(())
    }

    pub fn load(data: &Path) -> Result<Self> {
        let Some(bytes) = read_optional(&data.join(FILE), MAX_BYTES)? else {
            return Ok(Self::default());
        };
        Ok(File::parse(&bytes)?.terminal)
    }

    pub fn save(&self, data: &Path) -> Result<()> {
        // Refuse to replace unrecognized/corrupt files, but allow users to
        // recover a valid config whose shell executable has disappeared.
        Self::load(data)?;
        self.validate_shell()?;
        save_json(&data.join(FILE), &File::new(self.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, DirBuilder},
        os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kajo-portable-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn portable_transfer_omits_source_shell_and_preserves_destination_shell() {
        let source = Fixture::new();
        let destination = Fixture::new();
        let settings = br##"{"version":1,"terminal":{"font_size":18,"theme":"dark","colors":{"selection":"#4A5D78"},"scrollback_lines":2000,"shell":"/source/local-shell"}}"##;
        fs::write(source.0.join(FILE), settings).unwrap();
        let mut exported = Vec::new();
        PortablePreferences::from_local(&source.0)
            .unwrap()
            .write(&mut exported)
            .unwrap();
        assert_eq!(fs::read(source.0.join(FILE)).unwrap(), settings);
        assert!(!String::from_utf8_lossy(&exported).contains("/source/local-shell"));
        let transfer = source.0.join("transfer.json");
        fs::write(&transfer, exported).unwrap();
        let local = destination.0.join(FILE);
        fs::write(
            &local,
            br#"{"version":1,"terminal":{"theme":"light","font_family":"Monospace","shell":"/destination/missing-shell"}}"#,
        )
        .unwrap();

        PortablePreferences::read(&transfer)
            .unwrap()
            .apply(&destination.0)
            .unwrap();

        let mut expected = Preferences::load(&source.0).unwrap();
        expected.shell = Some("/destination/missing-shell".into());
        assert_eq!(Preferences::load(&destination.0).unwrap(), expected);
        assert_eq!(
            fs::metadata(local).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn portable_import_rejects_invalid_or_unsafe_input() {
        let fixture = Fixture::new();
        let path = fixture.0.join("transfer.json");
        for invalid in [
            r#"{"version":2,"terminal":{}}"#,
            r#"{"version":1,"terminal":{"font_size":90}}"#,
            r##"{"version":1,"terminal":{"colors":{"selection":"#xyz"}}}"##,
            r#"{"version":1,"terminal":{"shell":"/bin/sh"}}"#,
            r#"{"version":1,"terminal":{"tokens":[]}}"#,
            r#"{"version":1,"terminal":{"theme":"light","theme":"dark"}}"#,
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(
                PortablePreferences::read(&path).is_err(),
                "accepted {invalid}"
            );
        }
        let mut oversized = br#"{"version":1,"terminal":{}}"#.to_vec();
        oversized.resize(MAX_BYTES + 1, b' ');
        fs::write(&path, oversized).unwrap();
        assert!(PortablePreferences::read(&path).is_err());

        fs::write(&path, br#"{"version":1,"terminal":{}}"#).unwrap();
        let link = fixture.0.join("link.json");
        symlink(&path, &link).unwrap();
        assert!(PortablePreferences::read(&link).is_err());
        assert!(PortablePreferences::read(&fixture.0).is_err());
    }

    #[test]
    fn portable_transfer_refuses_to_replace_or_export_invalid_local_preferences() {
        let fixture = Fixture::new();
        let transfer = fixture.0.join("transfer.json");
        let local = fixture.0.join(FILE);
        let invalid = br#"{"version":1,"terminal":{"font_size":0}}"#;
        fs::write(&transfer, br#"{"version":1,"terminal":{}}"#).unwrap();
        fs::write(&local, invalid).unwrap();

        assert!(PortablePreferences::from_local(&fixture.0).is_err());
        assert!(PortablePreferences::read(&transfer)
            .unwrap()
            .apply(&fixture.0)
            .is_err());
        assert_eq!(fs::read(local).unwrap(), invalid);
    }
}
