//! Explicitly opened directories and saved layouts. Never stores live jobs.
use crate::{core::save_atomic, paths::read_optional, Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const VERSION: u32 = 1;
const FILE: &str = "navigation.json";
const LIMIT: usize = 512 * 1024;
const RECENT_LIMIT: usize = 12;
const SAVED_LIMIT: usize = 32;
const TAB_LIMIT: usize = 24;
const PATH_LIMIT: usize = 4096;
const NAME_LIMIT: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tab {
    pub title: Option<String>,
    pub directory: String,
    pub split_directory: Option<String>,
    #[serde(default)]
    pub stacked: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub root: String,
    pub name: Option<String>,
    pub tabs: Vec<Tab>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u32,
    entries: Vec<Entry>,
}

fn directory(path: &str) -> Result<()> {
    if path.len() > PATH_LIMIT
        || !Path::new(path).is_absolute()
        || path.chars().any(char::is_control)
    {
        return Err(Error::new(
            "A workspace folder needs an absolute local path.",
        ));
    }
    Ok(())
}

fn label(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.is_empty() || value.len() > NAME_LIMIT || value.chars().any(char::is_control) {
        return Err(Error::new("Use a single-line name of 1–256 UTF-8 bytes."));
    }
    Ok(value)
}

impl Store {
    fn validate(&self) -> Result<()> {
        if self.version != VERSION {
            return Err(Error::new("Unsupported workspace navigation version."));
        }
        let mut roots = BTreeSet::new();
        let mut saved = 0;
        let mut recent = 0;
        for entry in &self.entries {
            directory(&entry.root)?;
            if !roots.insert(&entry.root) {
                return Err(Error::new("Duplicate workspace directory."));
            }
            if let Some(name) = &entry.name {
                label(name)?;
                saved += 1;
            } else {
                if !entry.tabs.is_empty() {
                    return Err(Error::new("A saved layout needs a workspace name."));
                }
                recent += 1;
            }
            if entry.tabs.len() > TAB_LIMIT {
                return Err(Error::new(format!(
                    "Save at most {TAB_LIMIT} tabs in one workspace."
                )));
            }
            for tab in &entry.tabs {
                directory(&tab.directory)?;
                if let Some(title) = &tab.title {
                    label(title)?;
                }
                if let Some(split) = &tab.split_directory {
                    directory(split)?;
                } else if tab.stacked {
                    return Err(Error::new("A stacked split needs a second directory."));
                }
            }
        }
        if saved > SAVED_LIMIT || recent > RECENT_LIMIT {
            return Err(Error::new(format!(
                "Save at most {SAVED_LIMIT} named workspaces."
            )));
        }
        Ok(())
    }
}

pub fn load(data: &Path) -> Result<Vec<Entry>> {
    let Some(bytes) = read_optional(&data.join(FILE), LIMIT)? else {
        return Ok(Vec::new());
    };
    let store: Store = serde_json::from_slice(&bytes)
        .map_err(|error| Error::new(format!("Cannot read {FILE}: {error}")))?;
    store.validate()?;
    Ok(store.entries)
}

fn update(data: &Path, root: &str, edit: impl FnOnce(&mut Vec<Entry>)) -> Result<()> {
    directory(root)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(data.join("navigation.lock"))?;
    let info = lock.metadata()?;
    if !info.is_file() || info.uid() != crate::paths::uid() || info.mode() & 0o077 != 0 {
        return Err(Error::new("Kajo needs an owner-only navigation lock."));
    }
    lock.lock()?;
    let mut entries = load(data)?;
    edit(&mut entries);
    let store = Store {
        version: VERSION,
        entries,
    };
    store.validate()?;
    let bytes = serde_json::to_vec(&store)?;
    if bytes.len() >= LIMIT {
        return Err(Error::new(
            "Workspace navigation storage is full. Forget a workspace or save fewer tabs.",
        ));
    }
    save_atomic(&data.join(FILE), |file| {
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        Ok(())
    })
}

pub fn remember(data: &Path, root: &str) -> Result<()> {
    update(data, root, |entries| {
        let entry = entries
            .iter()
            .position(|entry| entry.root == root)
            .map(|index| entries.remove(index))
            .unwrap_or_else(|| Entry {
                root: root.into(),
                name: None,
                tabs: Vec::new(),
            });
        entries.insert(0, entry);
        let mut recent = 0;
        entries.retain(|entry| {
            if entry.name.is_some() {
                return true;
            }
            recent += 1;
            recent <= RECENT_LIMIT
        });
    })
}

pub fn save(data: &Path, root: &str, name: &str, tabs: Vec<Tab>) -> Result<()> {
    let name = label(name)?.to_owned();
    update(data, root, |entries| {
        entries.retain(|entry| entry.root != root);
        entries.insert(
            0,
            Entry {
                root: root.into(),
                name: Some(name),
                tabs,
            },
        );
    })
}

pub fn forget(data: &Path, root: &str) -> Result<()> {
    update(data, root, |entries| {
        entries.retain(|entry| entry.root != root)
    })
}
