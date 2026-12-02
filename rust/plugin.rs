use crate::{process, resolve_worktree, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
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
/// Bytes in a plugin or command ID.
pub const ID_BYTES: usize = 80;
pub const ARGUMENT_LIMIT: usize = 64;
pub const ARGUMENT_BYTES: usize = 4096;
pub const COMMAND_LIMIT: usize = 64;
/// Plugin runs at once, across all plugins.
pub const RUN_LIMIT: usize = 4;
/// User plugins in plugins.json, besides the bundled ones.
pub const PLUGIN_LIMIT: usize = 32;
const BUNDLED_GIT: &str = "kajo.git";
/// The bundled plugins' IDs, which no registration can take.
const BUNDLED: [&str; 2] = [BUNDLED_GIT, crate::workflow::ID];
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
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub command: String,
    pub label: String,
    #[serde(default)]
    pub input: Value,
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

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    #[serde(default)]
    disable_bundled_git: bool,
    #[serde(default)]
    plugins: Vec<Manifest>,
}

/// The plugins to offer: bundled Git, bundled Workflow when a tool it reads
/// is installed, then the registrations in `directory`. The bundled
/// executables sit beside `kajo`, Kajo's own executable.
pub fn manifests(directory: &Path, kajo: &Path) -> Result<Vec<Manifest>> {
    let mut config = load_config(directory)?;
    refuse_manifest_names(&config)?;
    let workflow = kajo.with_file_name(crate::workflow::EXECUTABLE);
    if workflow.is_file() {
        let tools = crate::workflow::Tools::installed();
        if let Some(manifest) = crate::workflow::manifest(&workflow, &tools) {
            config.plugins.insert(0, manifest);
        }
    }
    let git = kajo.with_file_name("kajo-git");
    if !config.disable_bundled_git && git.is_file() {
        config
            .plugins
            .insert(0, crate::git_workbench::manifest(&git));
    }
    Ok(config.plugins)
}

/// The user registrations as saved, to list or remove them, including any
/// that `manifests` refuses to use.
pub fn registered_plugins(directory: &Path) -> Result<Vec<Manifest>> {
    Ok(load_config(directory)?.plugins)
}

/// Registrations Kajo cannot use, but can still list and remove: an ID
/// ending in .json, which kajo plugin run reads as a manifest file, and a
/// bundled plugin's ID. None is used until removed.
fn refuse_manifest_names(config: &Config) -> Result<()> {
    for plugin in &config.plugins {
        let why = if plugin.id.ends_with(".json") {
            "a plugin ID cannot end in .json, which kajo plugin run reads as a manifest file"
        } else if BUNDLED.contains(&plugin.id.as_str()) {
            "that ID belongs to a plugin bundled with Kajo"
        } else {
            continue;
        };
        return Err(Error::new(format!(
            "plugins.json entry {0}: {why}. Remove it with kajo plugin remove {0} and register it under another ID.",
            plugin.id
        )));
    }
    Ok(())
}

fn load_config(directory: &Path) -> Result<Config> {
    let path = directory.join("plugins.json");
    let config: Config = match File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take((CONFIG_LIMIT + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > CONFIG_LIMIT {
                return Err(Error::new("Plugin configuration is too large."));
            }
            serde_json::from_slice(&bytes)?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Config {
            version: VERSION,
            ..Config::default()
        },
        Err(error) => return Err(error.into()),
    };
    if config.version != VERSION || config.plugins.len() > PLUGIN_LIMIT {
        return Err(Error::new("Unsupported plugin configuration."));
    }
    let mut seen = HashSet::new();
    for manifest in &config.plugins {
        manifest.validate()?;
        if manifest.id == "builtin"
            || manifest.id.starts_with("builtin.")
            || !seen.insert(manifest.id.clone())
        {
            return Err(Error::new("Duplicate or reserved plugin ID."));
        }
    }
    Ok(config)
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
        commands: vec![PluginCommand {
            id: "run".into(),
            label: label.into(),
            context,
            hidden: false,
            confirm,
            timeout_seconds: None,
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
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    manifest.validate_registration()?;
    Ok(manifest)
}

pub fn register(directory: &Path, manifest: Manifest) -> Result<()> {
    manifest.validate_registration()?;
    let _lock = lock_config(directory)?;
    let mut config = load_config(directory)?;
    refuse_manifest_names(&config)?;
    if config.plugins.iter().any(|plugin| plugin.id == manifest.id) {
        return Err(Error::new(
            "That plugin ID is already registered. Remove it before replacing it.",
        ));
    }
    if config.plugins.len() >= PLUGIN_LIMIT {
        return Err(Error::new(
            "Kajo supports up to 32 user plugins. Remove one before adding another.",
        ));
    }
    config.plugins.push(manifest);
    if serde_json::to_vec_pretty(&config)?.len() >= CONFIG_LIMIT {
        return Err(Error::new("Plugin configuration is too large."));
    }
    crate::core::save_json(&directory.join("plugins.json"), &config)
}

pub fn remove_plugin(directory: &Path, id: &str) -> Result<()> {
    let _lock = lock_config(directory)?;
    let mut config = load_config(directory)?;
    let index = config
        .plugins
        .iter()
        .position(|plugin| plugin.id == id)
        .ok_or_else(|| Error::new("No user plugin has that ID."))?;
    config.plugins.remove(index);
    crate::core::save_json(&directory.join("plugins.json"), &config)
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
        if BUNDLED.contains(&self.id.as_str())
            || self.id == "builtin"
            || self.id.starts_with("builtin.")
        {
            return Err(Error::new("That plugin ID is reserved by Kajo."));
        }
        if !identifier(&self.id) {
            return Err(Error::new(
                "Use a plugin ID of 1–80 lowercase ASCII letters, digits, dots or hyphens.",
            ));
        }
        // kajo plugin run takes a word ending in .json for a manifest file.
        if self.id.ends_with(".json") {
            return Err(Error::new(
                "A plugin ID cannot end in .json: kajo plugin run reads that as a manifest file.",
            ));
        }
        if !label(&self.label) {
            return Err(Error::new(
                "Use a nonempty plugin name of up to 160 bytes without control characters.",
            ));
        }
        if !self.executable.is_absolute() {
            return Err(Error::new("Use an absolute path to the plugin executable."));
        }
        self.validate()?;
        if !fs::metadata(&self.executable)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        {
            return Err(Error::new("Choose an installed executable file."));
        }
        Ok(())
    }

    pub fn registration_summary(&self) -> String {
        let mut summary = format!(
            "{} ({})\nExecutable: {:?}",
            self.label, self.id, self.executable
        );
        if !self.arguments.is_empty() {
            summary.push_str(&format!("\nArguments: {:?}", self.arguments));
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
        if !identifier(&self.id) {
            return Some(format!(
                "id must be 1–{ID_BYTES} lowercase ASCII letters, digits, dots or hyphens"
            ));
        }
        if !label(&self.label) {
            return Some(format!("label {LABEL_RULE}"));
        }
        if !self.executable.is_absolute() {
            return Some("executable must be an absolute path".into());
        }
        if self.arguments.len() > ARGUMENT_LIMIT {
            return Some(format!("at most {ARGUMENT_LIMIT} arguments"));
        }
        if let Some(index) = self
            .arguments
            .iter()
            .position(|arg| arg.len() > ARGUMENT_BYTES || arg.contains('\0'))
        {
            return Some(format!(
                "arguments[{index}] must be at most {ARGUMENT_BYTES} bytes without NUL"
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
        let packet = Invocation {
            version: VERSION,
            command: operation.into(),
            worktree,
            input,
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
        let mut command = Command::new(&self.executable);
        command.args(&self.arguments);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        for key in ["HOME", "LANG", "LC_ALL", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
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
        if !output.status.success() {
            return Err(Error::new(format!(
                "{} exited with {}: {}",
                self.label,
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        if matches!(self.output, OutputFormat::Text) {
            let text = String::from_utf8(output.stdout)
                .map_err(|_| Error::new("Plugin output is not UTF-8 text."))?;
            let view = View {
                title: spec.label.clone(),
                text,
                rows: vec![],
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

    fn validate_view(&self, view: &View) -> Result<()> {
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
        if view.rows.len() > ROW_LIMIT {
            return Some(format!("{} rows; at most {ROW_LIMIT}", view.rows.len()));
        }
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

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= TITLE_BYTES && !value.chars().any(char::is_control)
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

pub fn load_current() -> Result<Vec<Manifest>> {
    let dir = crate::Locations::resolve()?.data;
    manifests(&dir, &fs::canonicalize(std::env::current_exe()?)?)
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
