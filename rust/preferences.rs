use crate::{core::save_json, paths::read_optional, Error, Result};
use serde::{Deserialize, Serialize};
use std::{ffi::CString, path::Path};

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

    /// The configured shell is a local command. Importing/editing the file
    /// does not run it; the desktop only uses it to start a requested shell.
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
        let file: File = serde_json::from_slice(&bytes)
            .map_err(|error| Error::new(format!("Cannot read {FILE}: {error}")))?;
        if file.version != VERSION {
            return Err(Error::new(format!("Unsupported {FILE} version.")));
        }
        file.terminal.validate()?;
        Ok(file.terminal)
    }

    pub fn save(&self, data: &Path) -> Result<()> {
        // Refuse to replace unrecognized/corrupt files, but allow users to
        // recover a valid config whose shell executable has disappeared.
        Self::load(data)?;
        self.validate_shell()?;
        save_json(
            &data.join(FILE),
            &File {
                version: VERSION,
                terminal: self.clone(),
            },
        )
    }
}
