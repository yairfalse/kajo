use crate::{process, resolve_worktree, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

pub const VERSION: u32 = 1;

// The plugin limits. contract/*.schema.json states the same numbers, and
// Tests/plugin_host.rs fails when the two disagree.
/// Bytes in one request, including its trailing newline.
pub const INPUT_LIMIT: usize = 32 * 1024;
/// Bytes of stdout in one reply.
pub const REPLY_LIMIT: usize = 1024 * 1024;
/// Bytes of one row action's `input`, serialized as compact JSON.
pub const ACTION_INPUT_LIMIT: usize = INPUT_LIMIT / 2;
pub const ROW_LIMIT: usize = 1000;
pub const ACTION_LIMIT: usize = 6;
pub const LANE_LIMIT: usize = 128;
/// Bytes in a view title and in plugin, command and action labels.
pub const TITLE_BYTES: usize = 160;
pub const ROW_LABEL_BYTES: usize = 4096;
pub const GROUP_BYTES: usize = 160;
pub const DETAIL_BYTES: usize = 8192;
pub const LANE_BYTES: usize = 160;
pub const LANE_CHARACTERS: &str = " *|/\\-_.";
/// Columns a row's `graph` may use, numbered from 0.
pub const GRAPH_COLUMNS: usize = 32;
/// Lines in each of a `graph`'s lists.
pub const GRAPH_LINES: usize = 32;
/// Lane tones, numbered from 0: the desktops draw each in one of the
/// theme's lane colours.
pub const GRAPH_TONES: u8 = 6;
/// Marks on one row.
pub const MARK_LIMIT: usize = 6;
pub const MARK_BYTES: usize = 40;
/// Bytes in a plugin or command ID.
pub const ID_BYTES: usize = 80;
pub const ARGUMENT_LIMIT: usize = 64;
pub const ARGUMENT_BYTES: usize = 4096;
pub const COMMAND_LIMIT: usize = 64;
/// Plugin runs at once, across all plugins.
pub const RUN_LIMIT: usize = 4;
/// Your plugins in the plugins folder, besides the bundled ones.
pub const PLUGIN_LIMIT: usize = 32;
/// Tools one manifest, or one command, may require.
pub const REQUIRE_LIMIT: usize = 16;
/// Environment variables one manifest may receive.
pub const ENVIRONMENT_LIMIT: usize = 32;
/// Pinned commands Kajo shows in its title bar, bundled plugins first.
pub const PINNED_LIMIT: usize = 3;
/// Bytes in a view's `partial` reason.
pub const PARTIAL_BYTES: usize = DETAIL_BYTES;
/// Bytes in one manifest file, and in the list of plugins switched off.
const CONFIG_LIMIT: usize = 64 * 1024;
/// How long a command may run when its manifest does not say.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 8;
/// The longest deadline a command may declare.
pub const TIMEOUT_LIMIT_SECONDS: u64 = 60;
static BINDINGS_WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PluginCommand {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub context: Context,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub confirm: bool,
    /// Seconds before Kajo stops the command, 1–60; 8 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// Added after the manifest's `arguments` when this command runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<String>,
    /// Tools this command reads, besides the manifest's. It is offered only
    /// when Kajo finds them all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Also a button in Kajo's title bar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

impl PluginCommand {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS))
    }

    fn valid_timeout(&self) -> bool {
        self.timeout_seconds
            .is_none_or(|seconds| (1..=TIMEOUT_LIMIT_SECONDS).contains(&seconds))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Context {
    #[default]
    None,
    Worktree,
    Selection,
    WorktreeSelection,
}

impl Context {
    pub fn description(self) -> &'static str {
        match self {
            Self::None => "No selected input or worktree",
            Self::Worktree => "Active worktree",
            Self::Selection => "Terminal selection",
            Self::WorktreeSelection => "Worktree and selection",
        }
    }

    pub fn needs_worktree(self) -> bool {
        matches!(self, Self::Worktree | Self::WorktreeSelection)
    }
    pub fn needs_selection(self) -> bool {
        matches!(self, Self::Selection | Self::WorktreeSelection)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    pub id: String,
    pub label: String,
    pub executable: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<String>,
    #[serde(default, skip_serializing_if = "OutputFormat::is_json")]
    pub output: OutputFormat,
    /// Tools every command reads. Kajo finds each the way it finds a
    /// program named without a path, and passes their paths in the request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Environment variables Kajo passes when they are set, besides the
    /// few every plugin gets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<String>,
    pub commands: Vec<PluginCommand>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    #[default]
    Json,
    Text,
}

impl OutputFormat {
    fn is_json(&self) -> bool {
        matches!(self, Self::Json)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub version: u32,
    pub command: String,
    pub worktree: Option<String>,
    #[serde(default)]
    pub input: Value,
    /// The command's required tools, by absolute path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub command: String,
    pub label: String,
    #[serde(default)]
    pub input: Value,
}

/// One line of a `Graph`: its column and its tone.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub col: u8,
    pub tone: u8,
}

/// The graph beside one row, laid out by the plugin (`graph::layout` does it
/// for a list of commits): the row's node, the lines that come down into it,
/// the lines it sends down, and the lines that pass by from top to bottom in
/// their column. `more` counts lanes left out of a graph too wide to draw.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Graph {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<Lane>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub up: Vec<Lane>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub down: Vec<Lane>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass: Vec<Lane>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// What a mark says about its row. The desktops draw it in a role colour,
/// always as the mark's own words: the colour never carries the meaning
/// alone.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    /// Ordinary text.
    #[default]
    Plain,
    /// Secondary, or not known.
    Quiet,
    /// Done or proven.
    Good,
    /// Needs a look.
    Warn,
    /// Failed, or blocks.
    Bad,
    /// Where you are, or a name to find.
    Accent,
}

/// A short word or two beside a row's label, such as a branch name or
/// `proven`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    pub text: String,
    #[serde(default)]
    pub tone: Tone,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    #[serde(default)]
    pub group: String,
    pub label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<Graph>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<Mark>,
    #[serde(default)]
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub rows: Vec<Row>,
    /// Why the view may be incomplete. Kajo shows it above the view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<String>,
    /// Show `text` as a one-line summary above the rows, each row on one or
    /// two lines.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact: bool,
    /// The row selected when the view opens, such as Git Graph's HEAD; the
    /// first row when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<usize>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Which plugins are switched off, bundled ones included: `kajo plugin
/// disable` writes it. A plugin that is off keeps its saved shortcuts.
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Switches {
    version: u32,
    #[serde(default)]
    disabled: Vec<String>,
}

/// The plugins that come with Kajo: ordinary manifests, built in. Their
/// programs are installed beside `kajo` and found only there.
const MACHINES: &str = "kajo.machines";
const BUNDLED_MANIFESTS: [&str; 3] = [
    include_str!("../plugins/git.json"),
    include_str!("../plugins/workflow.json"),
    include_str!("../plugins/machines.json"),
];

/// The bundled manifests, as declared.
pub fn bundled() -> Vec<Manifest> {
    BUNDLED_MANIFESTS
        .iter()
        .map(|text| {
            let manifest: Manifest = serde_json::from_str(text).expect("a bundled manifest parses");
            manifest.validate().expect("a bundled manifest is valid");
            manifest
        })
        .collect()
}

/// Whether a plugin that comes with Kajo has this ID.
pub fn is_bundled(id: &str) -> bool {
    bundled().iter().any(|manifest| manifest.id == id)
}

/// The plugins Kajo offers, and why any manifest in the plugins folder could
/// not be read. A broken manifest is skipped; the others still load.
#[derive(Debug, Default)]
pub struct Loaded {
    pub plugins: Vec<Manifest>,
    pub problems: Vec<String>,
}

/// One plugin as `kajo plugin list` shows it.
#[derive(Debug)]
pub struct Listing {
    pub manifest: Manifest,
    pub bundled: bool,
    pub enabled: bool,
    /// The labels of the commands Kajo offers.
    pub offered: Vec<String>,
    /// The program or tools Kajo could not find.
    pub missing: Vec<String>,
}

/// The folder of your plugins' manifests, one `<id>.json` each.
pub fn folder(directory: &Path) -> PathBuf {
    directory.join("plugins")
}

/// The plugins to offer: the bundled ones, then yours in ID order, less
/// those switched off. `kajo` is Kajo's own executable: bundled programs sit
/// beside it.
pub fn load(directory: &Path, kajo: &Path) -> Result<Loaded> {
    let disabled = load_switches(directory)?.disabled;
    let (yours, problems) = read_folder(directory)?;
    let home = kajo.parent();
    let mut plugins: Vec<Manifest> = bundled()
        .into_iter()
        .map(|manifest| (manifest, true))
        .chain(yours.into_iter().map(|manifest| (manifest, false)))
        .filter(|(manifest, _)| !disabled.contains(&manifest.id))
        .filter_map(|(manifest, bundled)| offer(&manifest, bundled, home).0)
        .collect();
    // Machines comes after yours, so that it never takes a button from one of them.
    plugins.sort_by_key(|plugin| plugin.id == MACHINES);
    // The title bar has room for a few; the rest stay in the palette.
    let mut pinned = 0;
    for command in plugins
        .iter_mut()
        .flat_map(|plugin| plugin.commands.iter_mut())
        .filter(|command| command.pinned)
    {
        pinned += 1;
        command.pinned = pinned <= PINNED_LIMIT;
    }
    Ok(Loaded { plugins, problems })
}

/// Every plugin, on or off, with what it offers and what it is missing, and
/// why any manifest could not be read.
pub fn list(directory: &Path, kajo: &Path) -> Result<(Vec<Listing>, Vec<String>)> {
    let disabled = load_switches(directory)?.disabled;
    let (yours, problems) = read_folder(directory)?;
    let home = kajo.parent();
    let listings = bundled()
        .into_iter()
        .map(|manifest| (manifest, true))
        .chain(yours.into_iter().map(|manifest| (manifest, false)))
        .map(|(manifest, bundled)| {
            let (offered, missing) = offer(&manifest, bundled, home);
            let offered = offered
                .map(|plugin| plugin.commands)
                .unwrap_or_default()
                .into_iter()
                .filter(|command| !command.hidden)
                .map(|command| command.label)
                .collect();
            Listing {
                enabled: !disabled.contains(&manifest.id),
                manifest,
                bundled,
                offered,
                missing,
            }
        })
        .collect();
    Ok((listings, problems))
}

/// The manifest as Kajo can run it, its program found and only the commands
/// whose tools are installed, or none; and what Kajo could not find.
fn offer(
    manifest: &Manifest,
    bundled: bool,
    home: Option<&Path>,
) -> (Option<Manifest>, Vec<String>) {
    fn note(missing: &mut Vec<String>, name: &str) {
        if !missing.iter().any(|known| known == name) {
            missing.push(name.to_string());
        }
    }
    let mut missing = Vec::new();
    let program = if bundled {
        home.map(|home| home.join(&manifest.executable))
            .filter(|path| is_executable(path))
    } else {
        find_program(&manifest.executable, home)
    };
    let Some(program) = program else {
        note(&mut missing, &manifest.executable.to_string_lossy());
        return (None, missing);
    };
    let installed = |tool: &str| find_program(Path::new(tool), home).is_some();
    for tool in manifest.requires.iter().filter(|tool| !installed(tool)) {
        note(&mut missing, tool);
    }
    if !missing.is_empty() {
        return (None, missing);
    }
    let mut commands = Vec::new();
    for command in &manifest.commands {
        let absent: Vec<&String> = command
            .requires
            .iter()
            .filter(|tool| !installed(tool))
            .collect();
        // A command missing a tool is kept as a hidden row-action target, so
        // a view offering it stays valid; it is not offered, pinned or run.
        let mut kept = command.clone();
        if !absent.is_empty() {
            kept.hidden = true;
            kept.pinned = false;
        }
        commands.push(kept);
        for tool in absent {
            note(&mut missing, tool);
        }
    }
    if commands.iter().all(|command| command.hidden) {
        return (None, missing);
    }
    let offered = Manifest {
        executable: program,
        commands,
        ..manifest.clone()
    };
    (Some(offered), missing)
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Where Kajo looks for a program named without a path, after the folder of
/// its own executable: `PATH`, then where tools are usually installed when
/// Kajo starts from the desktop with a short `PATH`.
pub fn program_folders(home: Option<&Path>) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = home.map(Path::to_path_buf).into_iter().collect();
    if let Some(path) = std::env::var_os("PATH") {
        folders.extend(std::env::split_paths(&path));
    }
    if let Some(user) = std::env::var_os("HOME").map(PathBuf::from) {
        folders.extend([user.join(".local/bin"), user.join(".cargo/bin")]);
    }
    folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    folders
}

/// The program at an absolute path, or the first executable file `name` in
/// `folders`, absolute folders only. Paths that are not UTF-8 are skipped:
/// a request carries them as text.
pub fn find_in(name: &Path, folders: &[PathBuf]) -> Option<PathBuf> {
    if name.is_absolute() {
        return is_executable(name).then(|| name.to_path_buf());
    }
    let name = name.to_str().filter(|name| tool_name(name))?;
    folders
        .iter()
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .filter(|path| path.to_str().is_some())
        .find(|path| is_executable(path))
}

/// `name` as Kajo finds it, given the folder of Kajo's own executable.
pub fn find_program(name: &Path, home: Option<&Path>) -> Option<PathBuf> {
    find_in(name, &program_folders(home))
}

/// The folder of the running Kajo executable.
fn kajo_home() -> Option<PathBuf> {
    let kajo = fs::canonicalize(std::env::current_exe().ok()?).ok()?;
    kajo.parent().map(Path::to_path_buf)
}

/// Your manifests in the plugins folder, in ID order, and why any could not
/// be read.
fn read_folder(directory: &Path) -> Result<(Vec<Manifest>, Vec<String>)> {
    let folder = folder(directory);
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()))
        }
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        // Only `<id>.json` is a plugin; Kajo's own temporary files start with a dot.
        if let Some(name) = entry?
            .file_name()
            .to_str()
            .filter(|name| name.ends_with(".json") && !name.starts_with('.'))
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    let (mut plugins, mut problems) = (Vec::new(), Vec::new());
    for name in names {
        let id = name.strip_suffix(".json").unwrap_or(&name).to_string();
        if plugins.len() == PLUGIN_LIMIT {
            problems.push(format!(
                "plugins/{name}: Kajo reads at most {PLUGIN_LIMIT} plugins. Remove one with kajo plugin remove to use this one."
            ));
            continue;
        }
        match read_registered(&folder.join(&name), &id) {
            Ok(manifest) => plugins.push(manifest),
            Err(error) => problems.push(format!(
                "plugins/{name}: {error} Fix it, or remove it with kajo plugin remove {id}."
            )),
        }
    }
    Ok((plugins, problems))
}

/// A manifest from the plugins folder: valid, not taking a bundled or
/// reserved ID, in a file named after its ID.
fn read_registered(path: &Path, id: &str) -> Result<Manifest> {
    let manifest = read_manifest_file(path)?;
    refuse_reserved(&manifest.id)?;
    manifest.validate()?;
    if manifest.id != id {
        return Err(Error::new(format!(
            "It declares the ID {0}; its file must be named {0}.json.",
            manifest.id
        )));
    }
    Ok(manifest)
}

fn refuse_reserved(id: &str) -> Result<()> {
    if is_bundled(id) || id == "builtin" || id.starts_with("builtin.") {
        return Err(Error::new("That plugin ID is reserved by Kajo."));
    }
    // kajo plugin run takes a word ending in .json for a manifest file.
    if id.ends_with(".json") {
        return Err(Error::new(
            "A plugin ID cannot end in .json: kajo plugin run reads that as a manifest file.",
        ));
    }
    Ok(())
}

/// Your registered plugins that Kajo can read, to list or remove them.
pub fn registered_plugins(directory: &Path) -> Result<Vec<Manifest>> {
    Ok(read_folder(directory)?.0)
}

fn load_switches(directory: &Path) -> Result<Switches> {
    let path = directory.join("disabled-plugins.json");
    let switches: Switches = match File::open(&path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take((CONFIG_LIMIT + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > CONFIG_LIMIT {
                return Err(Error::new("disabled-plugins.json is too large."));
            }
            serde_json::from_slice(&bytes)
                .map_err(|error| Error::new(format!("disabled-plugins.json: {error}.")))?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Switches {
            version: VERSION,
            ..Switches::default()
        },
        Err(error) => return Err(error.into()),
    };
    if switches.version != VERSION {
        return Err(Error::new("disabled-plugins.json: unsupported version."));
    }
    Ok(switches)
}

/// Switch a plugin, bundled or yours, on or off.
pub fn set_enabled(directory: &Path, id: &str, enabled: bool) -> Result<()> {
    // Under the lock removal takes, so a plugin cannot go between the check
    // and the write.
    let _lock = lock_config(directory)?;
    let known = is_bundled(id)
        || registered_plugins(directory)?
            .iter()
            .any(|plugin| plugin.id == id);
    let mut switches = load_switches(directory)?;
    let off = switches.disabled.iter().any(|disabled| disabled == id);
    // An ID still listed as off can be switched on, even once it is gone.
    if !known && !off {
        return Err(Error::new(format!("No plugin has the ID {id}.")));
    }
    if enabled == !off {
        return Ok(());
    }
    if enabled {
        switches.disabled.retain(|disabled| disabled != id);
    } else {
        switches.disabled.push(id.to_string());
    }
    crate::core::save_json(&directory.join("disabled-plugins.json"), &switches)
}

pub fn add_text_plugin(
    directory: &Path,
    id: &str,
    label: &str,
    executable: PathBuf,
    arguments: Vec<String>,
    context: Context,
    confirm: bool,
) -> Result<()> {
    register(
        directory,
        text_manifest(id, label, executable, arguments, context, confirm),
    )
}

pub fn text_manifest(
    id: &str,
    label: &str,
    executable: PathBuf,
    arguments: Vec<String>,
    context: Context,
    confirm: bool,
) -> Manifest {
    Manifest {
        version: VERSION,
        id: id.into(),
        label: label.into(),
        executable,
        arguments,
        output: OutputFormat::Text,
        requires: Vec::new(),
        environment: Vec::new(),
        commands: vec![PluginCommand {
            id: "run".into(),
            label: label.into(),
            context,
            hidden: false,
            confirm,
            timeout_seconds: None,
            arguments: Vec::new(),
            requires: Vec::new(),
            pinned: false,
        }],
    }
}

pub fn suggested_id(label: &str) -> String {
    let mut id = label
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    id.truncate(80);
    if id.is_empty() || id == "builtin" {
        "local-command".into()
    } else {
        id
    }
}

pub fn read_manifest(path: &Path) -> Result<Manifest> {
    let manifest = read_manifest_file(path)?;
    manifest.validate_registration()?;
    Ok(manifest)
}

/// A manifest file, parsed but not yet checked.
fn read_manifest_file(path: &Path) -> Result<Manifest> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::new("Choose a regular JSON manifest file."));
    }
    let mut bytes = Vec::new();
    file.take((CONFIG_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > CONFIG_LIMIT {
        return Err(Error::new("Plugin manifest exceeds 64 KiB."));
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| Error::new(format!("Invalid plugin manifest: {error}.")))
}

/// Copy `manifest` into the plugins folder as `<id>.json`.
pub fn register(directory: &Path, manifest: Manifest) -> Result<()> {
    manifest.validate_registration()?;
    let _lock = lock_config(directory)?;
    let folder = folder(directory);
    match fs::DirBuilder::new().mode(0o700).create(&folder) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let path = folder.join(format!("{}.json", manifest.id));
    if fs::symlink_metadata(&path).is_ok() {
        return Err(Error::new(
            "That plugin ID is already registered. Remove it before replacing it.",
        ));
    }
    let count = fs::read_dir(&folder)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".json") && !name.starts_with('.'))
        })
        .count();
    if count >= PLUGIN_LIMIT {
        return Err(Error::new(
            "Kajo supports up to 32 user plugins. Remove one before adding another.",
        ));
    }
    // Saved as Kajo reads it back, within the same limit.
    if serde_json::to_vec_pretty(&manifest)?.len() + 1 > CONFIG_LIMIT {
        return Err(Error::new("Plugin manifest exceeds 64 KiB."));
    }
    crate::core::save_json(&path, &manifest)
}

/// Register `manifest` only if it, and the program Kajo finds for it, are
/// what the person reviewed under `stamp` (`Manifest::review_stamp`).
pub fn register_reviewed(directory: &Path, manifest: Manifest, stamp: &str) -> Result<()> {
    if manifest.review_stamp() != stamp {
        return Err(Error::new(
            "The manifest or its program changed after you reviewed it. Import it again.",
        ));
    }
    register(directory, manifest)
}

/// Delete your plugin's manifest, `<id>.json`, even one Kajo cannot use.
/// A bundled plugin can only be switched off.
pub fn remove_plugin(directory: &Path, id: &str) -> Result<()> {
    if !identifier(id) {
        return Err(Error::new("No user plugin has that ID."));
    }
    let _lock = lock_config(directory)?;
    // Read before deleting, so a switch file Kajo cannot read changes nothing.
    let mut switches = load_switches(directory)?;
    match fs::remove_file(folder(directory).join(format!("{id}.json"))) {
        Ok(()) => {
            // Registered again later, it starts on. A broken file that took a
            // bundled plugin's ID leaves that plugin's switch alone.
            if !is_bundled(id) && switches.disabled.iter().any(|disabled| disabled == id) {
                switches.disabled.retain(|disabled| disabled != id);
                crate::core::save_json(&directory.join("disabled-plugins.json"), &switches)?;
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && is_bundled(id) => Err(Error::new(
            format!("{id} comes with Kajo. Switch it off with kajo plugin disable {id}."),
        )),
        // Already deleted, but its switch was not saved: finish the removal.
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && switches.disabled.iter().any(|disabled| disabled == id) =>
        {
            switches.disabled.retain(|disabled| disabled != id);
            crate::core::save_json(&directory.join("disabled-plugins.json"), &switches)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(Error::new("No user plugin has that ID."))
        }
        Err(error) => Err(error.into()),
    }
}

fn lock_config(directory: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join(".plugins.lock"))?;
    file.lock()?;
    Ok(file)
}

impl Manifest {
    fn validate_registration(&self) -> Result<()> {
        refuse_reserved(&self.id)?;
        if !plugin_id(&self.id) {
            return Err(Error::new(
                "Use a plugin ID of 1–80 lowercase ASCII letters, digits, dots or hyphens, starting with a letter or digit.",
            ));
        }
        if !label(&self.label) {
            return Err(Error::new(
                "Use a nonempty plugin name of up to 160 bytes without control characters.",
            ));
        }
        self.validate()?;
        if find_program(&self.executable, kajo_home().as_deref()).is_none() {
            return Err(Error::new(format!(
                "Kajo could not find the program {}. Install it, or name it by its absolute path.",
                self.executable.display()
            )));
        }
        Ok(())
    }

    /// A stamp of this manifest and of the program Kajo finds for it, as an
    /// import preview shows them: registering checks the operator approved
    /// the same.
    pub fn review_stamp(&self) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.revision().hash(&mut hasher);
        find_program(&self.executable, kajo_home().as_deref()).hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    /// A short stamp of this manifest as Kajo offers it. A desktop that runs
    /// a command by plugin ID passes it back, so a plugin that changed in
    /// the meantime is not run under the old registration.
    pub fn revision(&self) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        serde_json::to_string(self)
            .unwrap_or_default()
            .hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    pub fn registration_summary(&self) -> String {
        let mut summary = format!(
            "{} ({})\nExecutable: {:?}",
            self.label, self.id, self.executable
        );
        match find_program(&self.executable, kajo_home().as_deref()) {
            Some(found) => summary.push_str(&format!("\nProgram found: {}", found.display())),
            None => summary.push_str("\nProgram not found"),
        }
        if !self.arguments.is_empty() {
            summary.push_str(&format!("\nArguments: {:?}", self.arguments));
        }
        if !self.requires.is_empty() {
            summary.push_str(&format!("\nRequires: {}", self.requires.join(", ")));
        }
        if !self.environment.is_empty() {
            summary.push_str(&format!("\nEnvironment: {}", self.environment.join(", ")));
        }
        for command in &self.commands {
            let context = command.context.description();
            summary.push_str(&format!(
                "\n• {}: {}{}{}",
                command.label,
                context,
                if command.hidden {
                    " · Hidden action"
                } else {
                    ""
                },
                if command.confirm {
                    " · Confirms before running"
                } else {
                    ""
                }
            ));
            if let Some(seconds) = command.timeout_seconds {
                summary.push_str(&format!(" · Stops after {seconds} s"));
            }
            if command.pinned {
                summary.push_str(" · Pinned to the title bar");
            }
            if !command.arguments.is_empty() {
                summary.push_str(&format!(" · Arguments: {:?}", command.arguments));
            }
            if !command.requires.is_empty() {
                summary.push_str(&format!(" · requires {}", command.requires.join(", ")));
            }
        }
        summary.push_str("\n\nWhen run, this executable has your user permissions.");
        summary
    }

    pub fn command(&self, id: &str) -> Result<&PluginCommand> {
        self.commands
            .iter()
            .find(|cmd| cmd.id == id)
            .ok_or_else(|| Error::new("Plugin command is not registered."))
    }

    fn validate(&self) -> Result<()> {
        match self.problem() {
            Some(problem) => Err(Error::new(format!("Invalid plugin manifest: {problem}."))),
            None => Ok(()),
        }
    }

    /// The first rule this manifest breaks, if any.
    fn problem(&self) -> Option<String> {
        if self.version != VERSION {
            return Some(format!("version must be {VERSION}"));
        }
        if !plugin_id(&self.id) {
            return Some(format!(
                "id must be 1–{ID_BYTES} lowercase ASCII letters, digits, dots or hyphens, starting with a letter or digit"
            ));
        }
        if !label(&self.label) {
            return Some(format!("label {LABEL_RULE}"));
        }
        if !program_name(&self.executable) {
            return Some(
                "executable must be an absolute path, or a program name without a slash".into(),
            );
        }
        if let Some(problem) = arguments_problem("arguments", &self.arguments) {
            return Some(problem);
        }
        if let Some(problem) = requires_problem("requires", &self.requires) {
            return Some(problem);
        }
        if self.environment.len() > ENVIRONMENT_LIMIT {
            return Some(format!("at most {ENVIRONMENT_LIMIT} environment names"));
        }
        if let Some(index) = self
            .environment
            .iter()
            .position(|name| !environment_name(name))
        {
            return Some(format!(
                "environment[{index}] must be a variable name of letters, digits and _, not PATH and not starting with KAJO_"
            ));
        }
        if self.commands.is_empty() || self.commands.len() > COMMAND_LIMIT {
            return Some(format!("declare 1–{COMMAND_LIMIT} commands"));
        }
        let mut seen = HashSet::new();
        for (index, command) in self.commands.iter().enumerate() {
            if !identifier(&command.id) || command.id.contains('.') {
                return Some(format!(
                    "commands[{index}].id must be 1–{ID_BYTES} lowercase ASCII letters, digits or hyphens"
                ));
            }
            if !label(&command.label) {
                return Some(format!("commands[{index}].label {LABEL_RULE}"));
            }
            if !command.valid_timeout() {
                return Some(format!(
                    "commands[{index}].timeout_seconds must be 1–{TIMEOUT_LIMIT_SECONDS}"
                ));
            }
            if !seen.insert(&command.id) {
                return Some(format!(
                    "commands[{index}].id repeats an earlier command ID"
                ));
            }
            let at = format!("commands[{index}]");
            if let Some(problem) = arguments_problem(&format!("{at}.arguments"), &command.arguments)
            {
                return Some(problem);
            }
            if self.arguments.len() + command.arguments.len() > ARGUMENT_LIMIT {
                return Some(format!(
                    "{at} runs with more than {ARGUMENT_LIMIT} arguments"
                ));
            }
            if let Some(problem) = requires_problem(&format!("{at}.requires"), &command.requires) {
                return Some(problem);
            }
            if command.pinned && command.hidden {
                return Some(format!("{at} cannot be both pinned and hidden"));
            }
        }
        if self
            .commands
            .iter()
            .filter(|command| command.pinned)
            .count()
            > 1
        {
            return Some("at most one command may be pinned".into());
        }
        None
    }

    pub fn invoke_registered(
        &self,
        operation: &str,
        worktree: Option<&str>,
        input: Value,
        confirmed: bool,
        ticket: &str,
    ) -> Result<View> {
        let current = load_current()?
            .plugins
            .into_iter()
            .find(|manifest| manifest.id == self.id)
            .ok_or_else(|| {
                Error::new("Plugin is no longer registered. Reopen Plugins to refresh.")
            })?;
        // The captured registration supplied the context and any confirmation shown to the user.
        if &current != self {
            return Err(Error::new(
                "Plugin registration changed. Reopen Plugins before running it.",
            ));
        }
        current.invoke(operation, worktree, input, confirmed, ticket)
    }

    pub fn invoke(
        &self,
        operation: &str,
        worktree: Option<&str>,
        input: Value,
        confirmed: bool,
        ticket: &str,
    ) -> Result<View> {
        self.validate()?;
        let spec = self.command(operation)?;
        if spec.confirm && !confirmed {
            return Err(Error::new("Confirm this plugin action first."));
        }
        if spec.context.needs_selection()
            && !input.as_str().is_some_and(|text| !text.trim().is_empty())
        {
            return Err(Error::new("Select text in the active terminal first."));
        }
        let guard = Running::start(ticket)?;
        let worktree = if !spec.context.needs_worktree() {
            None
        } else {
            let path = worktree.ok_or_else(|| Error::new("Choose a local Git worktree first."))?;
            Some(resolve_worktree(Path::new(path))?)
        };
        let home = kajo_home();
        let program = find_program(&self.executable, home.as_deref()).ok_or_else(|| {
            Error::new(format!(
                "{} is not installed: Kajo could not find {}.",
                self.label,
                self.executable.display()
            ))
        })?;
        let mut tools = BTreeMap::new();
        for tool in self.requires.iter().chain(&spec.requires) {
            let path = find_program(Path::new(tool), home.as_deref())
                .and_then(|path| path.to_str().map(str::to_string))
                .ok_or_else(|| {
                    Error::new(format!(
                        "{} needs {tool}, which Kajo could not find.",
                        spec.label
                    ))
                })?;
            tools.insert(tool.clone(), path);
        }
        let packet = Invocation {
            version: VERSION,
            command: operation.into(),
            worktree,
            input,
            tools,
        };
        let mut bytes = match self.output {
            OutputFormat::Json => serde_json::to_vec(&packet)?,
            OutputFormat::Text => packet
                .input
                .as_str()
                .filter(|_| spec.context.needs_selection())
                .map_or_else(Vec::new, |text| text.as_bytes().to_vec()),
        };
        if self.output.is_json() {
            bytes.push(b'\n');
        }
        if bytes.len() > INPUT_LIMIT {
            return Err(Error::new("Plugin input is too large."));
        }
        let mut command = Command::new(&program);
        command.args(&self.arguments).args(&spec.arguments);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        let names = ["HOME", "LANG", "LC_ALL", "TMPDIR"].into_iter();
        for key in names.chain(self.environment.iter().map(String::as_str)) {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        // Kajo's own programs use the data folder that Kajo uses. No other plugin is told.
        if is_bundled(&self.id) {
            if let Some(folder) = std::env::var_os("KAJO_DATA_DIR") {
                command.env("KAJO_DATA_DIR", folder);
            }
        }
        // A worktree command starts in its verified checkout; others in `/`.
        command.current_dir(packet.worktree.as_deref().unwrap_or("/"));
        let output = process::run(
            &mut command,
            &bytes,
            REPLY_LIMIT,
            spec.timeout(),
            (!spec.confirm).then_some(guard.flag.as_ref()),
            true,
        )?;
        if output.truncated {
            return Err(Error::new("Plugin reply exceeded the limit."));
        }
        // Exit 4 from a text plugin: a result, but only part of one.
        let partial = matches!(self.output, OutputFormat::Text) && output.status.code() == Some(4);
        if !output.status.success() && !partial {
            let said = String::from_utf8_lossy(&output.stderr);
            let (label, status) = (&self.label, output.status);
            return Err(Error::new(match said.trim() {
                "" => format!("{label} exited with {status}."),
                said => format!("{label} exited with {status}: {said}"),
            }));
        }
        if matches!(self.output, OutputFormat::Text) {
            let text = String::from_utf8(output.stdout)
                .map_err(|_| Error::new("Plugin output is not UTF-8 text."))?;
            let said = String::from_utf8_lossy(&output.stderr);
            let view = View {
                title: spec.label.clone(),
                text,
                partial: partial.then(|| match said.trim() {
                    "" => format!("{} gave a partial result (exit 4).", self.label),
                    said => format!("{} (exit 4)", clip(said, PARTIAL_BYTES - 9)),
                }),
                ..View::default()
            };
            self.validate_view(&view)?;
            return Ok(view);
        }
        let reply: Reply = serde_json::from_slice(&output.stdout)
            .map_err(|error| Error::new(format!("Invalid plugin reply: {error}.")))?;
        match (reply.version, reply.view, reply.error) {
            (VERSION, Some(view), None) => {
                self.validate_view(&view)?;
                Ok(view)
            }
            (VERSION, None, Some(error)) => Err(Error::new(error)),
            (VERSION, Some(_), Some(_)) => Err(Error::new(
                "Invalid plugin reply: give a view or an error, not both.",
            )),
            (VERSION, None, None) => {
                Err(Error::new("Invalid plugin reply: give a view or an error."))
            }
            _ => Err(Error::new(format!(
                "Invalid plugin reply: version must be {VERSION}."
            ))),
        }
    }

    pub(crate) fn validate_view(&self, view: &View) -> Result<()> {
        match self.view_problem(view) {
            Some(problem) => Err(Error::new(format!("Invalid plugin view: {problem}."))),
            None => Ok(()),
        }
    }

    /// The first rule this view breaks, if any.
    fn view_problem(&self, view: &View) -> Option<String> {
        if !label(&view.title) {
            return Some(format!("title {LABEL_RULE}"));
        }
        if let Some(partial) = &view.partial {
            if partial.trim().is_empty() || partial.len() > PARTIAL_BYTES {
                return Some(format!(
                    "partial must be 1–{PARTIAL_BYTES} bytes, not blank"
                ));
            }
        }
        if view.rows.len() > ROW_LIMIT {
            return Some(format!("{} rows; at most {ROW_LIMIT}", view.rows.len()));
        }
        if let Some(focus) = view.focus.filter(|&focus| focus >= view.rows.len()) {
            return Some(format!(
                "focus is row {focus}, but the view has {} rows",
                view.rows.len()
            ));
        }
        let has_graph = view.rows.iter().any(|row| row.graph.is_some());
        for (index, row) in view.rows.iter().enumerate() {
            for (field, value, limit) in [
                ("label", &row.label, ROW_LABEL_BYTES),
                ("group", &row.group, GROUP_BYTES),
                ("detail", &row.detail, DETAIL_BYTES),
            ] {
                if value.len() > limit {
                    return Some(format!(
                        "rows[{index}].{field} is {} bytes; at most {limit}",
                        value.len()
                    ));
                }
            }
            if row.lanes.len() > LANE_LIMIT {
                return Some(format!(
                    "rows[{index}] has {} lanes; at most {LANE_LIMIT}",
                    row.lanes.len()
                ));
            }
            if let Some(lane) = row.lanes.iter().position(|line| {
                line.len() > LANE_BYTES || !line.chars().all(|ch| LANE_CHARACTERS.contains(ch))
            }) {
                return Some(format!(
                    "rows[{index}].lanes[{lane}] may hold only spaces and {} in at most {LANE_BYTES} bytes",
                    LANE_CHARACTERS.trim_start()
                ));
            }
            if let Some(graph) = &row.graph {
                if let Some(problem) = graph_problem(graph) {
                    return Some(format!("rows[{index}].graph {problem}"));
                }
                if !row.lanes.is_empty() {
                    return Some(format!("rows[{index}] has both lanes and a graph"));
                }
            }
            if has_graph && !row.lanes.is_empty() {
                return Some(format!(
                    "rows[{index}] has lanes, but other rows of this view have a graph; use one or the other"
                ));
            }
            if row.marks.len() > MARK_LIMIT {
                return Some(format!(
                    "rows[{index}] has {} marks; at most {MARK_LIMIT}",
                    row.marks.len()
                ));
            }
            if let Some(mark) = row.marks.iter().position(|mark| {
                mark.text.trim().is_empty()
                    || mark.text.len() > MARK_BYTES
                    || mark.text.chars().any(char::is_control)
            }) {
                return Some(format!(
                    "rows[{index}].marks[{mark}].text must be 1–{MARK_BYTES} bytes, not blank, without control characters"
                ));
            }
            if row.actions.len() > ACTION_LIMIT {
                return Some(format!(
                    "rows[{index}] has {} actions; at most {ACTION_LIMIT}",
                    row.actions.len()
                ));
            }
            for (number, action) in row.actions.iter().enumerate() {
                let at = format!("rows[{index}].actions[{number}]");
                if !label(&action.label) {
                    return Some(format!("{at}.label {LABEL_RULE}"));
                }
                if self.command(&action.command).is_err() {
                    return Some(format!("{at}.command names no command in this manifest"));
                }
                let size =
                    serde_json::to_vec(&action.input).map_or(usize::MAX, |bytes| bytes.len());
                if size > ACTION_INPUT_LIMIT {
                    return Some(format!(
                        "{at}.input is {size} bytes as JSON; at most {ACTION_INPUT_LIMIT}"
                    ));
                }
            }
        }
        None
    }
}

const LABEL_RULE: &str = "must be 1–160 bytes, not blank, without control characters";

/// The first rule a row's graph breaks, if any.
fn graph_problem(graph: &Graph) -> Option<String> {
    for (name, lines) in [
        ("up", &graph.up),
        ("down", &graph.down),
        ("pass", &graph.pass),
    ] {
        if lines.len() > GRAPH_LINES {
            return Some(format!(
                "has {} {name} lines; at most {GRAPH_LINES}",
                lines.len()
            ));
        }
    }
    let lines = graph
        .node
        .iter()
        .chain(&graph.up)
        .chain(&graph.down)
        .chain(&graph.pass);
    for line in lines {
        if usize::from(line.col) >= GRAPH_COLUMNS || line.tone >= GRAPH_TONES {
            return Some(format!(
                "uses column {} and tone {}; columns are 0–{} and tones 0–{}",
                line.col,
                line.tone,
                GRAPH_COLUMNS - 1,
                GRAPH_TONES - 1
            ));
        }
    }
    None
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
}

/// A plugin ID, which names its file `<id>.json`: never a hidden one.
fn plugin_id(value: &str) -> bool {
    identifier(value)
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= TITLE_BYTES && !value.chars().any(char::is_control)
}

/// A program or tool named without a path: letters, digits, `.`, `_`, `+`
/// and `-`, not starting with a dot.
fn tool_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= ID_BYTES
        && !value.starts_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn program_name(path: &Path) -> bool {
    path.is_absolute() || path.to_str().is_some_and(tool_name)
}

fn environment_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= ID_BYTES
        && value != "PATH"
        && !value.starts_with("KAJO_")
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn arguments_problem(at: &str, arguments: &[String]) -> Option<String> {
    if arguments.len() > ARGUMENT_LIMIT {
        return Some(format!("at most {ARGUMENT_LIMIT} {at}"));
    }
    arguments
        .iter()
        .position(|arg| arg.len() > ARGUMENT_BYTES || arg.contains('\0'))
        .map(|index| format!("{at}[{index}] must be at most {ARGUMENT_BYTES} bytes without NUL"))
}

fn requires_problem(at: &str, tools: &[String]) -> Option<String> {
    if tools.len() > REQUIRE_LIMIT {
        return Some(format!("{at} names at most {REQUIRE_LIMIT} tools"));
    }
    tools.iter().position(|tool| !tool_name(tool)).map(|index| {
        format!(
            "{at}[{index}] must be a program name: letters, digits, ., _, + and -, without a slash"
        )
    })
}

/// At most `bytes` of `text`, whole characters.
pub(crate) fn clip(text: &str, bytes: usize) -> String {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

type RunningMap = Mutex<BTreeMap<String, Arc<AtomicBool>>>;
fn running() -> &'static RunningMap {
    static REGISTRY: OnceLock<RunningMap> = OnceLock::new();
    REGISTRY.get_or_init(RunningMap::default)
}

struct Running<'a> {
    ticket: &'a str,
    flag: Arc<AtomicBool>,
}
impl<'a> Running<'a> {
    fn start(ticket: &'a str) -> Result<Self> {
        let mut map = running().lock().expect("plugin registry");
        if ticket.is_empty()
            || ticket.len() > 80
            || map.len() >= RUN_LIMIT
            || map.contains_key(ticket)
        {
            return Err(Error::new(
                "Too many plugin requests or invalid invocation ID.",
            ));
        }
        let flag = Arc::new(AtomicBool::new(false));
        map.insert(ticket.into(), flag.clone());
        Ok(Self { ticket, flag })
    }
}
impl Drop for Running<'_> {
    fn drop(&mut self) {
        running()
            .lock()
            .expect("plugin registry")
            .remove(self.ticket);
    }
}

pub fn cancel(ticket: &str) {
    if let Some(flag) = running().lock().expect("plugin registry").get(ticket) {
        flag.store(true, Ordering::Relaxed);
    }
}

pub fn load_current() -> Result<Loaded> {
    let dir = crate::Locations::resolve()?.data;
    load(&dir, &fs::canonicalize(std::env::current_exe()?)?)
}

/// Run a command of the plugin with this ID, if Kajo still offers it at
/// `revision`: how a desktop that keeps only the ID and stamp runs it.
#[allow(clippy::too_many_arguments)]
pub fn invoke_current(
    id: &str,
    revision: &str,
    operation: &str,
    worktree: Option<&str>,
    input: Value,
    confirmed: bool,
    ticket: &str,
) -> Result<View> {
    let current = load_current()?
        .plugins
        .into_iter()
        .find(|manifest| manifest.id == id)
        .ok_or_else(|| Error::new("Plugin is no longer registered. Reopen Plugins to refresh."))?;
    if current.revision() != revision {
        return Err(Error::new(
            "Plugin registration changed. Reopen Plugins before running it.",
        ));
    }
    current.invoke(operation, worktree, input, confirmed, ticket)
}

pub type Bindings = BTreeMap<String, String>;

pub fn load_bindings(directory: &Path) -> Result<Bindings> {
    let path = directory.join("shortcuts.json");
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Bindings::new()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Err(Error::new("Shortcut configuration is too large."));
    }
    let bindings = serde_json::from_slice(&bytes)?;
    validate_bindings(&bindings)?;
    Ok(bindings)
}

pub fn save_bindings(directory: &Path, bindings: &Bindings) -> Result<()> {
    write_bindings(directory, bindings, None)
}

/// Save an edit only while the file still matches the bindings it was based on.
pub fn replace_bindings(directory: &Path, previous: &Bindings, bindings: &Bindings) -> Result<()> {
    write_bindings(directory, bindings, Some(previous))
}

fn write_bindings(
    directory: &Path,
    bindings: &Bindings,
    previous: Option<&Bindings>,
) -> Result<()> {
    let _guard = BINDINGS_WRITE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(previous) = previous {
        if load_bindings(directory)? != *previous {
            return Err(Error::new(
                "Shortcuts changed on disk. Try setting the shortcut again.",
            ));
        }
    }
    validate_bindings(bindings)?;
    crate::core::save_json(&directory.join("shortcuts.json"), bindings)
}

fn validate_bindings(bindings: &Bindings) -> Result<()> {
    let mut seen = HashSet::new();
    if bindings.len() > 256
        || bindings.iter().any(|(id, key)| {
            !identifier(id) || (!key.is_empty() && (!label(key) || !seen.insert(key)))
        })
    {
        return Err(Error::new("Invalid or duplicate shortcut."));
    }
    Ok(())
}
