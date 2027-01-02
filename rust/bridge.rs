use crate::attention::{issue_attention_token, AttentionSignal};
use crate::commands::{self, Platform, Registry};
use crate::deck::{self, Deck, PaneId};
use crate::side::Side;
use crate::transport::{FRAME_TIMEOUT, REPLY_TIMEOUT};
use crate::workbench::{preview_file, work_sessions};
use crate::{
    agent_context, inspect, resolve_worktree, worktree_changes, AgentContext, AgentTool, Error,
    Request, Result, Workspace,
};
use crate::{context, navigation, preferences};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    ffi::{c_char, CStr, CString},
    path::Path,
    sync::{mpsc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

// Leave time to write an error before the publisher's reply deadline.
const PUBLICATION_TIMEOUT: Duration = REPLY_TIMEOUT.saturating_sub(FRAME_TIMEOUT);

/// The publication socket, served by the shared transport. The desktop
/// takes requests with `transport.next` and answers them with
/// `transport.reply`; the transport keeps the authentication, framing,
/// limits and worker bound in one place.
#[derive(Default)]
struct Listener {
    state: Mutex<ListenerState>,
    arrived: Condvar,
}

#[derive(Default)]
struct ListenerState {
    next_ticket: u64,
    /// Requests waiting for the desktop, with the ticket that answers each.
    waiting: VecDeque<WaitingPublication>,
    /// Where each handed-out request's answer goes.
    answers: HashMap<u64, mpsc::Sender<Result<()>>>,
    /// Why the listener stopped, once it has.
    stopped: Option<String>,
}

struct WaitingPublication {
    ticket: u64,
    request: Request,
    deadline: Instant,
}

fn listener() -> &'static Listener {
    static LISTENER: OnceLock<Listener> = OnceLock::new();
    LISTENER.get_or_init(Listener::default)
}

impl Listener {
    fn bind(&'static self) -> Result<()> {
        let server = crate::transport::Server::bind(&crate::Locations::resolve()?.runtime)?;
        thread::Builder::new()
            .name("kajo-listener".into())
            .spawn(move || {
                let outcome = server.serve(|request| self.perform(request, PUBLICATION_TIMEOUT));
                let reason = outcome.err().map_or_else(
                    || "Kajo stopped accepting publications.".to_owned(),
                    |error| error.to_string(),
                );
                self.state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stopped = Some(reason);
                self.arrived.notify_all();
            })?;
        Ok(())
    }

    /// Hand one request to the desktop and wait for its answer.
    fn perform(&self, request: Request, timeout: Duration) -> Result<()> {
        let (answer, answered) = mpsc::channel();
        let deadline = Instant::now() + timeout;
        let ticket = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.next_ticket += 1;
            let ticket = state.next_ticket;
            state.waiting.push_back(WaitingPublication {
                ticket,
                request,
                deadline,
            });
            state.answers.insert(ticket, answer);
            ticket
        };
        self.arrived.notify_one();
        match answered.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(outcome) => outcome,
            Err(_) => {
                drop(answered);
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.answers.remove(&ticket);
                state.waiting.retain(|waiting| waiting.ticket != ticket);
                Err(Error::new("Kajo did not handle the publication in time."))
            }
        }
    }

    /// The next request, or `None` after `timeout` with nothing to do.
    fn next(&self, timeout: Option<Duration>) -> Result<Option<(u64, Request)>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let empty = |state: &mut ListenerState| {
            let now = Instant::now();
            state.waiting.retain(|item| item.deadline > now);
            state.stopped.is_none() && state.waiting.is_empty()
        };
        let mut state = match timeout {
            Some(timeout) => {
                self.arrived
                    .wait_timeout_while(state, timeout, empty)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => self
                .arrived
                .wait_while(state, empty)
                .unwrap_or_else(PoisonError::into_inner),
        };
        if let Some(reason) = &state.stopped {
            return Err(Error::new(reason.clone()));
        }
        Ok(state
            .waiting
            .pop_front()
            .map(|item| (item.ticket, item.request)))
    }

    fn reply(&self, ticket: u64, error: Option<String>) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = || Error::new("That publication is no longer waiting for a reply.");
        state
            .answers
            .remove(&ticket)
            .ok_or_else(expired)?
            .send(error.map_or(Ok(()), |error| Err(Error::new(error))))
            .map_err(|_| expired())
    }
}

#[cfg(test)]
#[test]
fn publications_that_expire_in_the_queue_are_never_handed_to_the_desktop() {
    let listener = Listener::default();
    let request = Request::new(crate::Selection::Json, "null".into(), None);
    assert_eq!(
        listener
            .perform(request, Duration::ZERO)
            .unwrap_err()
            .to_string(),
        "Kajo did not handle the publication in time."
    );
    assert!(listener.next(Some(Duration::ZERO)).unwrap().is_none());
    assert!(listener.reply(1, None).is_err());
}

/// The one deck of the running app. The desktop drives it through `Call::Deck`
/// and redraws from the view that every reply carries.
fn the_deck() -> MutexGuard<'static, Deck> {
    static DECK: OnceLock<Mutex<Deck>> = OnceLock::new();
    DECK.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// What is open beside the terminals. The app keeps each result's view and
/// knows it by the number it chose. Lock the deck first when you need both.
fn the_side() -> MutexGuard<'static, Side<u64>> {
    static SIDE: OnceLock<Mutex<Side<u64>>> = OnceLock::new();
    SIDE.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// One request from the macOS app. Unknown keys are refused, so a renamed
/// Swift field fails loudly instead of being read as absent. Variants without
/// fields are `{}` structs because serde skips that check for unit variants.
#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Call {
    Deck {
        deck: DeckCall,
    },
    Side {
        side: SideCall,
    },
    Commands {
        commands: CommandsCall,
    },
    Transport {
        transport: TransportCall,
    },
    CheckDesktopLaunch {},
    DataDirectory {},
    Inspect {
        request: Request,
    },
    Load {
        path: String,
    },
    Save {
        path: String,
        workspace: Workspace,
    },
    AddProject {
        workspace: Workspace,
        name: String,
    },
    ResolveWorktree {
        path: String,
    },
    RegisterWorktree {
        workspace: Workspace,
        project: String,
        root: String,
    },
    AgentContext {
        path: String,
    },
    AgentArgs {
        context: AgentContext,
        tool: AgentTool,
        task: String,
    },
    WorktreeChanges {
        path: String,
    },
    PreviewFile {
        path: String,
        reference: Option<String>,
    },
    WorkSessions {
        executable: String,
        worktrees: Vec<String>,
    },
    AttentionToken {},
    AttentionSignal {
        request: Request,
    },
    NavigationLoad {},
    NavigationRemember {
        root: String,
    },
    NavigationSave {
        root: String,
        name: String,
        navigation_tabs: Vec<navigation::Tab>,
    },
    NavigationForget {
        root: String,
    },
    ContextSnapshot {
        root: String,
    },
    ContextChange {
        root: String,
        context_action: context::Action,
    },
    ContextPublication {
        root: String,
        context_view: crate::ViewData,
        context_source: Option<context::Source>,
    },
    ContextAttention {
        root: String,
        reason: String,
        context_source: Option<context::Source>,
        context_review: Option<context::ReviewHandoff>,
    },
    ContextTerminalExit {
        root: String,
        exit_code: Option<u8>,
    },
    ContextEvidence {
        root: String,
        record_id: u64,
    },
    ContextReviewView {
        root: String,
        record_id: u64,
        context_review_action: context::ReviewAction,
    },
    ContextAttentionRoots {},
    LoadPreferences {},
    SavePreferences {
        preferences: Box<preferences::Preferences>,
    },
    ResolvePalette {
        preferences: Box<preferences::Preferences>,
    },
    Repositories {
        live: Vec<String>,
    },
    Projects {
        path: Option<String>,
        live: Vec<String>,
        agents: Vec<String>,
    },
    Plugins {},
    PluginPreview {
        path: String,
    },
    PluginRegister {
        path: String,
        revision: String,
    },
    PluginAdd {
        provider: String,
        name: String,
        executable: String,
        arguments: Vec<String>,
        plugin_context: crate::plugin::Context,
        confirmed: bool,
    },
    PluginRemove {
        provider: String,
    },
    PluginInvoke {
        provider: String,
        revision: String,
        command: String,
        path: Option<String>,
        input: Option<Value>,
        confirmed: bool,
        ticket: String,
    },
    PluginCancel {
        ticket: String,
    },
    LoadBindings {},
    SaveBindings {
        bindings: crate::plugin::Bindings,
        previous_bindings: Option<crate::plugin::Bindings>,
    },
}

/// One change to the deck. Every reply is `{"result": ..., "view": ...}`:
/// the operation's own result and the whole tab strip to draw afterwards.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DeckCall {
    View {},
    Open {
        open: deck::Open,
    },
    Activate {
        pane: PaneId,
    },
    Close {
        pane: PaneId,
    },
    CloseAll {},
    /// The pane's program is gone. The result says whether the app closes the pane.
    Ended {
        pane: PaneId,
        /// None after a signal, or when nobody saw how it ended.
        code: Option<u8>,
        ran_ms: u64,
    },
    Cycle {
        forward: bool,
    },
    MoveTab {
        offset: isize,
    },
    OtherPane {},
    SetProgramTitle {
        pane: PaneId,
        title: String,
    },
    SetTabName {
        pane: PaneId,
        name: String,
    },
    PaneByToken {
        pane_token: String,
    },
    NoteAttention {
        request: Request,
        receipt: String,
    },
    DismissAttention {
        workspace: String,
        context_source: context::Source,
    },
    NextAttention {},
    /// The terminal bell rang in a pane.
    Bell {
        pane: PaneId,
    },
    /// Whether nobody can see the active tab.
    SetAway {
        away: bool,
    },
    WorkspacePane {
        root: String,
    },
    PreviousWorkspacePane {},
    Layout {
        root: String,
        /// Each live shell's current directory.
        directories: Vec<PaneDirectory>,
    },
    PrepareLayout {
        entry: navigation::Entry,
    },
    Inherit {
        child_directory: Option<String>,
    },
}

/// An operation on what is open beside the terminals, named by `action`.
/// Every reply carries what to draw. `result` is the app's number for a view.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SideCall {
    /// A tool published a result, from the pane `pane_token` names.
    Publish {
        result: u64,
        title: String,
        pane_token: Option<String>,
    },
    /// The person asked for a result.
    Show {
        result: u64,
        title: String,
        pane: Option<PaneId>,
    },
    OpenWorkshop {},
    OpenPlugin {
        pane: Option<PaneId>,
    },
    OpenReturn {},
    Close {},
    WorkspaceChanged {},
}

/// A live shell's current directory. A list, not a map keyed by pane:
/// JSON keys are strings, which serde cannot read as numbers inside an
/// internally tagged enum.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PaneDirectory {
    pane: PaneId,
    directory: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchRow {
    index: usize,
    title: String,
    detail: String,
}

impl commands::Searchable for SearchRow {
    fn title(&self) -> &str {
        &self.title
    }

    fn detail(&self) -> &str {
        &self.detail
    }
}

/// A question about the command registry. `available` names the built-ins
/// this desktop implements.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CommandsCall {
    /// Resolve a loaded snapshot for native controls without touching disk.
    Resolve {
        available: Vec<String>,
        manifests: Vec<OfferedPlugin>,
        bindings: crate::plugin::Bindings,
    },
    /// Rank native palette rows, including temporary choices.
    Rank { rows: Vec<SearchRow>, query: String },
    /// The bindings that give `id` the user's choice, to confirm and then
    /// save. `loaded` is what the desktop read, so the answer matches what
    /// the user sees; the save checks the file has not changed since.
    Assign {
        available: Vec<String>,
        id: String,
        choice: commands::Choice,
        loaded: CommandInputs,
    },
    /// What one command is, where it comes from, what it takes and its
    /// shortcuts, as the palette shows it.
    Describe {
        available: Vec<String>,
        id: String,
        loaded: CommandInputs,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommandInputs {
    manifests: Vec<OfferedPlugin>,
    bindings: crate::plugin::Bindings,
}

/// A plugin as the desktop holds it from `plugins`: enough to list its
/// commands. The core keeps the rest of the manifest.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OfferedPlugin {
    id: String,
    label: String,
    executable: String,
    commands: Vec<crate::plugin::PluginCommand>,
    revision: String,
    bundled: bool,
}

fn registry_manifests(plugins: Vec<OfferedPlugin>) -> Vec<crate::plugin::Manifest> {
    plugins
        .into_iter()
        .map(|plugin| {
            // Only the ID, name and commands list a plugin's palette rows.
            let _ = (plugin.revision, plugin.bundled);
            crate::plugin::Manifest {
                version: crate::plugin::VERSION,
                id: plugin.id,
                label: plugin.label,
                executable: plugin.executable.into(),
                arguments: Vec::new(),
                output: crate::plugin::OutputFormat::Json,
                requires: Vec::new(),
                environment: Vec::new(),
                commands: plugin.commands,
            }
        })
        .collect()
}

fn chord_key(chord: &commands::Chord, platform: Platform) -> Value {
    json!({
        "stored": chord.to_string(),
        "label": chord.label(platform),
        "gtk": chord.gtk_accelerator(),
        "mac": chord.mac_key(),
    })
}

fn command_keys(registry: &Registry, platform: Platform, id: &str) -> Vec<Value> {
    registry
        .shortcuts(id)
        .iter()
        .map(|chord| chord_key(chord, platform))
        .collect()
}

fn consult(call: CommandsCall) -> Result<Value> {
    let platform = Platform::current();
    Ok(match call {
        CommandsCall::Resolve {
            available,
            manifests,
            bindings,
        } => {
            let ids = available.iter().map(String::as_str).collect::<Vec<_>>();
            let manifests = registry_manifests(manifests);
            let registry = Registry::new(platform, &ids, &manifests, bindings);
            let entries = registry.entries(false);
            let keys = entries
                .iter()
                .filter_map(|entry| {
                    let keys = command_keys(&registry, platform, &entry.id);
                    (!keys.is_empty()).then_some((&entry.id, keys))
                })
                .collect::<HashMap<_, _>>();
            json!({
                "entries": entries,
                "keys": keys,
                "palette": chord_key(&commands::palette_chord(platform), platform),
                "hint": registry.recording_hint(),
            })
        }
        CommandsCall::Rank { rows, query } => json!(commands::matching(&rows, &query)
            .into_iter()
            .map(|row| row.index)
            .collect::<Vec<_>>()),
        CommandsCall::Assign {
            available,
            id,
            choice,
            loaded,
        } => {
            let ids = available.iter().map(String::as_str).collect::<Vec<_>>();
            let manifests = registry_manifests(loaded.manifests);
            let registry = Registry::new(platform, &ids, &manifests, loaded.bindings);
            json!(registry.assign(&id, &choice)?)
        }
        CommandsCall::Describe {
            available,
            id,
            loaded,
        } => {
            let ids = available.iter().map(String::as_str).collect::<Vec<_>>();
            let manifests = registry_manifests(loaded.manifests);
            let registry = Registry::new(platform, &ids, &manifests, loaded.bindings);
            json!(registry.describe(&id)?)
        }
    })
}

/// The publication socket, driven by the desktop.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum TransportCall {
    /// Start listening and return the worker count. Fails if another instance has the lock.
    Bind {},
    /// Wait for a request: `{"ticket", "request"}` or null if a deadline expires.
    /// With no timeout, block until a request arrives or return `{"stopped": "..."}`.
    Next {
        timeout_ms: Option<u64>,
    },
    /// Answer a request; `error` is shown to the publisher and leaves its view alone.
    Reply {
        ticket: u64,
        error: Option<String>,
    },
    Publish {
        directory: String,
        request: Request,
    },
    RaiseOpenFileLimit {},
}

fn listen(call: TransportCall) -> Result<Value> {
    Ok(match call {
        TransportCall::Bind {} => {
            listener().bind()?;
            json!(crate::transport::WORKERS)
        }
        TransportCall::Next { timeout_ms } => {
            match listener().next(timeout_ms.map(Duration::from_millis)) {
                Ok(Some((ticket, request))) => json!({ "ticket": ticket, "request": request }),
                Ok(None) => Value::Null,
                Err(error) => json!({ "stopped": error.to_string() }),
            }
        }
        TransportCall::Reply { ticket, error } => {
            listener().reply(ticket, error)?;
            json!(true)
        }
        TransportCall::Publish { directory, request } => {
            crate::transport::publish(Path::new(&directory), &request)?;
            json!(true)
        }
        TransportCall::RaiseOpenFileLimit {} => json!(crate::transport::raise_open_file_limit()?),
    })
}

fn drive(call: DeckCall) -> Result<Value> {
    let call = match call {
        DeckCall::PrepareLayout { entry } => {
            let layout = deck::Layout::prepare(entry, |path| Path::new(path).is_dir())?;
            let deck = the_deck();
            deck.check_room(&layout)?;
            return Ok(json!({ "result": layout, "view": deck.view() }));
        }
        DeckCall::Inherit { child_directory } => {
            let (active, view) = {
                let deck = the_deck();
                (deck.active().cloned(), deck.view())
            };
            let inherited = active
                .map(|pane| pane.inherit(child_directory.as_deref()))
                .unwrap_or_default();
            return Ok(json!({ "result": inherited, "view": view }));
        }
        other => other,
    };
    let mut deck = the_deck();
    let result = match call {
        DeckCall::View {} => Value::Null,
        DeckCall::Open { open } => json!(deck.open(open)?),
        DeckCall::Activate { pane } => json!(deck.activate(pane)),
        DeckCall::Close { pane } => json!(deck.close(pane)),
        DeckCall::CloseAll {} => {
            deck.close_all();
            Value::Null
        }
        DeckCall::Ended { pane, code, ran_ms } => {
            json!(deck.ended(pane, code, Duration::from_millis(ran_ms)))
        }
        DeckCall::Cycle { forward } => json!(deck.cycle(forward)),
        DeckCall::MoveTab { offset } => json!(deck.move_tab(offset)),
        DeckCall::OtherPane {} => json!(deck.other_pane()),
        DeckCall::SetProgramTitle { pane, title } => json!(deck.set_program_title(pane, &title)),
        DeckCall::SetTabName { pane, name } => json!(deck.set_tab_name(pane, &name)),
        DeckCall::PaneByToken { pane_token } => json!(deck.pane_by_token(&pane_token)),
        DeckCall::NoteAttention { request, receipt } => {
            let (workspace, source) =
                deck.note_attention(AttentionSignal::read(request)?, receipt)?;
            json!({ "workspace": workspace, "source": source })
        }
        DeckCall::DismissAttention {
            workspace,
            context_source,
        } => {
            deck.dismiss_attention(&workspace, &context_source);
            Value::Null
        }
        DeckCall::NextAttention {} => json!(deck
            .next_attention()
            .map(|(pane, reason)| json!({ "pane": pane, "reason": reason }))),
        DeckCall::Bell { pane } => json!(deck.bell(pane)),
        DeckCall::SetAway { away } => {
            deck.set_away(away);
            Value::Null
        }
        DeckCall::WorkspacePane { root } => json!(deck.workspace_pane(&root)),
        DeckCall::PreviousWorkspacePane {} => json!(deck.previous_workspace_pane()),
        DeckCall::Layout { root, directories } => {
            let directories: HashMap<PaneId, String> = directories
                .into_iter()
                .map(|entry| (entry.pane, entry.directory))
                .collect();
            json!(deck.layout(&root, |pane| directories.get(&pane.id).cloned()))
        }
        DeckCall::PrepareLayout { .. } | DeckCall::Inherit { .. } => unreachable!(),
    };
    Ok(json!({ "result": result, "view": deck.view() }))
}

fn beside(call: SideCall) -> Result<Value> {
    let deck = the_deck();
    let mut side = the_side();
    let mut back = None;
    let message = match call {
        SideCall::Publish {
            result,
            title,
            pane_token,
        } => Some(side.publish(&deck, result, &title, pane_token.as_deref())),
        SideCall::Show {
            result,
            title,
            pane,
        } => Some(side.show(result, &title, pane)),
        SideCall::OpenWorkshop {} => {
            side.open_workshop();
            None
        }
        SideCall::OpenPlugin { pane } => {
            side.open_plugin(pane);
            None
        }
        SideCall::OpenReturn {} => {
            side.open_return(&deck)?;
            None
        }
        SideCall::Close {} => {
            let closed = side.close(&deck);
            back = closed.back;
            closed.message
        }
        SideCall::WorkspaceChanged {} => side.workspace_changed(&deck),
    };
    Ok(json!({
        "open": side.open(),
        "opening": side.opening(),
        "waiting": side.waiting(),
        "back": back,
        "message": message,
    }))
}

pub(crate) fn dispatch(call: Call) -> Result<Value> {
    Ok(match call {
        Call::Deck { deck } => drive(deck)?,
        Call::Side { side } => beside(side)?,
        Call::Commands { commands } => consult(commands)?,
        Call::Transport { transport } => listen(transport)?,
        Call::CheckDesktopLaunch {} => {
            crate::Locations::check_desktop_launch()?;
            json!(true)
        }
        Call::DataDirectory {} => serde_json::to_value(crate::Locations::resolve()?.data)?,
        Call::Inspect { request } => serde_json::to_value(inspect(&request)?)?,
        Call::Load { path } => serde_json::to_value(Workspace::load(Path::new(&path))?)?,
        Call::Save { path, workspace } => {
            workspace.save(Path::new(&path))?;
            json!(true)
        }
        Call::AddProject {
            mut workspace,
            name,
        } => {
            workspace.add_project(&name)?;
            serde_json::to_value(workspace)?
        }
        Call::ResolveWorktree { path } => json!(resolve_worktree(Path::new(&path))?),
        Call::RegisterWorktree {
            mut workspace,
            project,
            root,
        } => {
            workspace.register_worktree(&project, &root)?;
            serde_json::to_value(workspace)?
        }
        Call::AgentContext { path } => serde_json::to_value(agent_context(Path::new(&path))?)?,
        Call::AgentArgs {
            context,
            tool,
            task,
        } => json!(tool.launch_args(&context, &task)?),
        Call::WorktreeChanges { path } => {
            serde_json::to_value(worktree_changes(Path::new(&path))?)?
        }
        Call::PreviewFile { path, reference } => {
            serde_json::to_value(preview_file(Path::new(&path), reference.as_deref())?)?
        }
        Call::WorkSessions {
            executable,
            worktrees,
        } => serde_json::to_value(work_sessions(Path::new(&executable), &worktrees)?)?,
        Call::AttentionToken {} => json!(issue_attention_token()?),
        Call::AttentionSignal { request } => {
            let signal = AttentionSignal::read(request)?;
            if let Some(review) = &signal.review {
                review.check(&crate::Locations::resolve()?.data)?;
            }
            serde_json::to_value(signal)?
        }
        Call::NavigationLoad {} => {
            serde_json::to_value(navigation::load(&crate::Locations::resolve()?.data)?)?
        }
        Call::NavigationRemember { root } => {
            navigation::remember(&crate::Locations::resolve()?.data, &root)?;
            json!(true)
        }
        Call::NavigationSave {
            root,
            name,
            navigation_tabs,
        } => {
            navigation::save(
                &crate::Locations::resolve()?.data,
                &root,
                &name,
                navigation_tabs,
            )?;
            json!(true)
        }
        Call::NavigationForget { root } => {
            navigation::forget(&crate::Locations::resolve()?.data, &root)?;
            json!(true)
        }
        Call::ContextAttentionRoots {} => json!(context::attention_roots(
            &crate::Locations::resolve()?.data
        )?),
        Call::ContextSnapshot { root } => serde_json::to_value(context::snapshot(
            &crate::Locations::resolve()?.data,
            &root,
        )?)?,
        Call::ContextChange {
            root,
            context_action,
        } => {
            context::change(&crate::Locations::resolve()?.data, &root, context_action)?;
            json!(true)
        }
        Call::ContextPublication {
            root,
            context_view,
            context_source,
        } => {
            context::record_publication(
                &crate::Locations::resolve()?.data,
                &root,
                &context_view,
                context_source,
            )?;
            json!(true)
        }
        Call::ContextAttention {
            root,
            reason,
            context_source,
            context_review,
        } => {
            context::record_attention_with_review(
                &crate::Locations::resolve()?.data,
                &root,
                &reason,
                context_source,
                context_review,
            )?;
            json!(true)
        }
        Call::ContextTerminalExit { root, exit_code } => {
            context::record_terminal_exit(&crate::Locations::resolve()?.data, &root, exit_code)?;
            json!(true)
        }
        Call::ContextEvidence { root, record_id } => serde_json::to_value(context::evidence(
            &crate::Locations::resolve()?.data,
            &root,
            record_id,
        )?)?,
        Call::ContextReviewView {
            root,
            record_id,
            context_review_action,
        } => serde_json::to_value(context::review_view(
            &crate::Locations::resolve()?.data,
            &root,
            record_id,
            context_review_action,
        )?)?,
        Call::LoadPreferences {} => serde_json::to_value(preferences::Preferences::load(
            &crate::Locations::resolve()?.data,
        )?)?,
        Call::SavePreferences { mut preferences } => {
            let data = crate::Locations::resolve()?.data;
            // The macOS settings have no field for it, and must not clear it.
            preferences.lasting_unset = preferences::Preferences::load(&data)?.lasting_unset;
            preferences.save(&data)?;
            json!(true)
        }
        Call::ResolvePalette { preferences } => {
            serde_json::to_value(crate::theme::Palette::resolve(&preferences))?
        }
        Call::Repositories { live } => serde_json::to_value(crate::repositories::gather(
            &crate::Locations::resolve()?.data,
            &live,
        ))?,
        Call::Projects { path, live, agents } => {
            serde_json::to_value(crate::repositories::projects(
                &crate::Locations::resolve()?.data,
                path.as_deref().map(Path::new),
                &live,
                &agents,
            ))?
        }
        Call::Plugins {} => {
            // The desktop keeps each plugin's revision and runs its commands
            // by ID and revision, so it need not mirror the manifest format.
            let loaded = crate::plugin::load_current()?;
            let plugins: Vec<Value> = loaded
                .plugins
                .iter()
                .map(|manifest| -> Result<Value> {
                    let mut value = serde_json::to_value(manifest)?;
                    value["revision"] = json!(manifest.revision());
                    value["bundled"] = json!(crate::plugin::is_bundled(&manifest.id));
                    value["graph_commands"] = json!(manifest.commands.iter().find_map(|command| {
                        crate::git_workbench::graph_review(&manifest.id, command)
                            .map(|review| [&*command.id, review])
                    }));
                    Ok(value)
                })
                .collect::<Result<_>>()?;
            json!({ "plugins": plugins, "problems": loaded.problems })
        }
        Call::PluginPreview { path } => {
            let manifest = crate::plugin::read_manifest(Path::new(&path))?;
            json!({
                "summary": manifest.registration_summary(),
                "manifest": manifest,
                "revision": manifest.review_stamp(),
            })
        }
        Call::PluginRegister { path, revision } => {
            // Register the manifest the person reviewed, not a newer file.
            let manifest = crate::plugin::read_manifest(Path::new(&path))?;
            let data = crate::Locations::resolve()?.data;
            crate::plugin::register_reviewed(&data, manifest, &revision)?;
            json!(true)
        }
        Call::PluginAdd {
            provider,
            name,
            executable,
            arguments,
            plugin_context,
            confirmed,
        } => {
            let id = if provider.is_empty() {
                crate::plugin::suggested_id(&name)
            } else {
                provider
            };
            crate::plugin::add_text_plugin(
                &crate::Locations::resolve()?.data,
                &id,
                &name,
                executable.into(),
                arguments,
                plugin_context,
                confirmed,
            )?;
            json!(true)
        }
        Call::PluginRemove { provider } => {
            crate::plugin::remove_plugin(&crate::Locations::resolve()?.data, &provider)?;
            json!(true)
        }
        Call::PluginInvoke {
            provider,
            revision,
            command,
            path,
            input,
            confirmed,
            ticket,
        } => serde_json::to_value(crate::plugin::invoke_current(
            &provider,
            &revision,
            &command,
            path.as_deref(),
            input.unwrap_or(Value::Null),
            confirmed,
            &ticket,
        )?)?,
        Call::PluginCancel { ticket } => {
            crate::plugin::cancel(&ticket);
            json!(true)
        }
        Call::LoadBindings {} => serde_json::to_value(crate::plugin::load_bindings(
            &crate::Locations::resolve()?.data,
        )?)?,
        Call::SaveBindings {
            bindings,
            previous_bindings,
        } => {
            let directory = crate::Locations::resolve()?.data;
            match previous_bindings {
                Some(previous) => {
                    crate::plugin::replace_bindings(&directory, &previous, &bindings)?
                }
                None => crate::plugin::save_bindings(&directory, &bindings)?,
            }
            json!(true)
        }
    })
}

#[no_mangle]
unsafe extern "C" fn kajo_call(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return std::ptr::null_mut();
    }
    // Input is a NUL-terminated JSON string borrowed for this call only.
    let reply = respond(CStr::from_ptr(input).to_bytes(), dispatch);
    CString::new(reply.to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// Answer one bridge request as `{"value": ...}` or `{"error": ...}`. A
/// panic becomes an error reply; unwinding into Swift would abort the app.
pub(crate) fn respond(input: &[u8], dispatch: impl FnOnce(Call) -> Result<Value>) -> Value {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serde_json::from_slice(input)
            .map_err(Error::from)
            .and_then(dispatch)
    }));
    match result {
        Ok(Ok(value)) => json!({ "value": value }),
        Ok(Err(error)) => json!({ "error": error.to_string() }),
        Err(panic) => {
            let detail = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no details");
            json!({ "error": format!("Kajo core failed unexpectedly: {detail}") })
        }
    }
}

#[no_mangle]
unsafe extern "C" fn kajo_free(output: *mut c_char) {
    if !output.is_null() {
        // The interface returns ownership only via CString::into_raw in kajo_call.
        drop(CString::from_raw(output));
    }
}
