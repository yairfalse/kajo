# Kajo Git: design for the first plugin

Kajo ships an optional Git workbench through its public plugin interface.
The interface gives other tools the same place in Kajo. The workbench borrows
GitKraken's readable branch
graph and Magit's keyboard-first review flow. The shell remains useful without
the plugin, and an operator can choose a different provider for the same work.

## What the operator should be able to do

From a worktree terminal, run **Git: Review Worktree** from the palette or a
shortcut. The view names the exact checkout and shows the branch and HEAD, then
the staged, unstaged, conflicted, and untracked paths. Select a row to inspect
its side of the diff; the same path can appear under both staged and unstaged.
Show which side the operator is reading. An untracked path can be opened with
the existing explicitly invoked file preview; don't read its contents just to
populate the list. Escape returns focus to the originating terminal when it
still exists.

**Git Graph**, the Git plugin's pinned History command, uses the focused local shell's current
worktree and draws the history of every local branch, that worktree's HEAD
and the HEAD of every other worktree of the clone, children before their
parents, with that worktree's HEAD selected and in the leftmost lane. When
busier branches would push that HEAD past the first commits, the window
widens to reach it (up to 900 commits) and says so. Each commit carries its
names as marks: `HEAD` and the branch checked out here (accent), other
branches, remote branches and tags, and `worktree <folder>` where another
worktree, such as an agent's, has it checked out. Git Graph follows when the
focused terminal process changes checkouts, not when terminal output prints
a path. Moving within the same checkout leaves the open commit detail alone.
While a local directory is outside Git, the graph retries periodically
so initializing a checkout works without changing directories.
Automatic following applies only to the shipped History command.

Outside a checkout, Git Graph on Linux keeps the graph it showed last, also the next time
Kajo starts. The line above it names the repository. It follows the shell again once that
enters a checkout. If there is no last graph, and always on macOS, **Projects** opens in
place; its button is above every graph. It searches live shells,
saved and recent workspaces, and Workshop registrations. In a Toimija
workspace it also includes immediate Git checkout folders (no recursive
scan or Toimija executable required). Local outstanding attention and
agents started by Kajo appear first, then repositories with an open shell, then those
someone worked in last, as Git's own logs tell. Work in any working copy of a repository
counts. On Linux a repository has one row, and its other known working copies are folded
under it, as one graph shows the branches of all. The marks don't claim to cover
GitHub reviews or agents started elsewhere. Projects shows when it sampled
that activity. **Refresh** checks the shell's checkout again and updates the
snapshot if Projects stays open. Choosing a graph or a worktree
**Review** here doesn't move the shell. **Pin** keeps that checkout on screen;
**Follow Shell** resumes following. If the shell's directory can't be read,
Kajo shows Projects rather than assuming a previous checkout. If a
repository isn't listed, use **Choose Folder…** without moving the shell.
On Linux, **Ctrl+F** focuses the project search. **Enter** opens the
first match's graph; **Shift+Enter** opens its review.

Select a commit or invoke **Git: Inspect Selected Commit** on a hash
selected in the terminal to open the same commit detail view. Show the full ID and parents;
label which parent a merge diff is against. The Workflow plugin's
**Sykli: Proof for Selected Commit** asks Sykli about that **exact** commit; a
later command can bring verified Toimija sessions alongside the worktree.
Git does not infer who owns a change, whether a check passed, or whether an
agent has finished.

## What belongs where

| Owner | Responsibility |
| --- | --- |
| Kajo host | Commands, shortcut conflicts, worktree and selection capture, bounded process execution, native rendering, focus, and opening read-only file references. No Git-specific UI toolkit or terminal access for plugins. |
| Bundled Git plugin | A Rust executable built and packaged with Kajo. It turns Git data into commands and native view descriptions. It uses the same installation and invocation contract as alternatives. |
| Git | Authoritative repository, index, worktree, objects and refs. Keep using the system Git executable; do not add another Git implementation. |
| Toimija and Sykli | Session identity and proof, respectively. The bundled Workflow plugin reads both through their own JSON reports. |

Today `rust/core.rs` already resolves worktrees, disambiguates commit IDs, and
wraps read-only Git calls. `worktree_changes` currently assembles status and two
full patches into inspector text. Keep the existing public CLI and inspector
behavior; reuse the Git guardrails and commit resolution from the shared Rust
code. Add structured reads and fetch patches on demand instead of parsing the
old display text. The macOS Rust bridge and Linux desktop can share validation
and invocation logic; only widget rendering and focus behavior belong in the
native hosts.

## Public plugin contract

- **Registration:** Start with a versioned manifest and an executable the user
  explicitly enables (or disables for a bundled plugin). Declare a unique
  plugin ID, stable namespaced command IDs, labels, and the context each command
  needs. Do not auto-load executables from a checkout. Multiple providers can
  coexist under distinct IDs. The operator binds the provider they prefer;
  installing one cannot silently replace an existing command or binding.
- **Invocation:** For the first release, start a child on demand with an argument
  vector, not a shell. Send one versioned JSON request on stdin and receive one
  bounded reply on stdout; stderr is diagnostic. Include only declared context,
  such as a verified local worktree and, for **Inspect Commit**, the explicitly
  selected text. No transcript, terminal-input API, or implicit remote path
  mapping. Keep this separate from the current Unix socket: that socket accepts
  inspection and attention publications, not command execution requests.
- **Replies:** Native list and text views have explicit row actions.
  A row action invokes a registered command with typed row data. The Git
  provider's **Preview File** is its own hidden `preview` command: the
  bundled `kajo-git` links Kajo's worktree-contained preview code
  (`kajo::workbench::preview_path`) and returns the file as text. The host
  offers no file preview to other plugins. Replies cannot
  embed shell, HTML, or arbitrary app
  code. Keep the originating checkout in host-owned view context; neither tab
  switching nor row data can retarget it. For a history view the host can draw
  native colored lanes from bounded topology data, not plugin-supplied code.
- **Execution and trust:** Run off the UI thread with a deadline, request and
  output limits, and bounded concurrency. Kill and reap abandoned work and
  discard late results after a view closes or another request supersedes them.
  Show loading, failure, and truncated results explicitly; preserve the last
  good view on refresh failure. Plugins are explicitly trusted same-user
  programs, not sandboxed by this protocol. The host should not pass attention
  tokens or unrelated session environment to plugin processes.
- **Bindings:** Save bindings against stable IDs, not display names. The palette
  shows provider and current shortcut and offers **Set Shortcut**: press the
  desired chord, see any conflict, and confirm a replacement. Built-ins and
  plugins use the same flow; shell keys stay with the terminal by default.
  Remember a disabled provider's bindings without silently redirecting them.

How Kajo finds, registers and switches off plugins, bundled ones included,
is the [plugin standard](plugins.md): the bundled manifests in `plugins/`,
yours one `<id>.json` each in the `plugins` folder of Kajo's data
directory, and `kajo plugin disable kajo.git` to switch off bundled Git.
Open **Plugins** to pick up changes while Kajo is running. Kajo does not discover plugin registrations in worktrees. The
declared context limits what Kajo sends to an executable, not what it can
access: plugins run with your user permissions. If a registration is removed or
changed while a picker or workbench is open, its old actions cannot start a new
run. Reopen **Plugins** to select the current registration.

The **Plugins** button opens a searchable list of enabled plugin commands
with the same shortcut controls as the command palette. **Add Command…**
registers an executable with literal arguments. **Import Manifest…** reviews
the program, arguments and each command’s context before registering the
manifest. **Manage Plugins…** removes registrations without deleting their
executables or saved shortcuts. A pinned command, such as **Git Graph**, also
has a button in the title bar.

To define a simple plugin, register an ordinary program and argument list:

```sh
kajo plugin add short-status "Short Git Status" --worktree -- /usr/bin/git status --short
kajo plugin list
kajo plugin remove short-status
```

This writes `short-status.json` into the plugins folder without running the program. `--worktree` sets
its current directory to the verified checkout, `--selection` sends the selected
text unchanged on stdin, and `--worktree-selection` does both. With no context
flag, the command has no selected input or checkout and starts in `/`. Use
`--confirm` if the command should prompt before running. A simple plugin
renders stdout as plain UTF-8; exit 4 shows it marked partial, and any other
nonzero exit and stderr are shown as an error. Pass the program by absolute
path or by a name Kajo finds, and separate arguments. No shell expands those
arguments. Every plugin, simple or JSON, runs with the same small environment:
see [how Kajo runs an instrument](instruments.md#how-kajo-runs-an-instrument).

`kajo plugin list` reads the manifests without running any plugin. It prints
every plugin, bundled and yours, on or off, with the commands it offers and
anything Kajo could not find. A manifest it cannot read is named on stderr
and the list exits 4.

Import a single provider manifest from a local file:

```sh
kajo plugin import example-review.json
kajo plugin import example-review.json --apply
```

The first command only previews the manifest. The second validates and registers
it without executing it or replacing an existing ID. To run a manifest's
command before registering it, use `kajo plugin run`; [Write an
instrument](instruments.md) covers it, the environment, every limit and the
JSON Schemas. Here is a runnable manifest
for a static JSON view. Replace `/usr/bin/printf` with its absolute path if it is
installed elsewhere:

```json
{
  "version": 1,
  "id": "example.review",
  "label": "Example Review",
  "executable": "/usr/bin/printf",
  "arguments": ["%s", "{\"version\":1,\"view\":{\"title\":\"Example Review\",\"rows\":[{\"label\":\"Ready\"}]}}"],
  "commands": [{"id": "show", "label": "Show Example Review"}]
}
```

Registering it saves it as `plugins/example.review.json` in Kajo's data
directory, within the same 64 KiB limit Kajo reads it back with.

Context is `none` (default), `worktree`, `selection`, or `worktree_selection`.
For a selection command `input` is the selected text. Otherwise the first call
has null input; row actions may pass JSON data to another command in the same
manifest. `hidden: true` omits a command from the palette without disabling row
actions. `confirm: true` requires an operator confirmation before invocation.
Bindings are persisted in `shortcuts.json`, keyed by plugin ID and command ID
joined with a dot. Command IDs are ASCII lowercase names without dots; provider
IDs can contain dots. The `builtin` namespace, `kajo.git` and `kajo.workflow`
are reserved.

The executable reads one request to EOF. A worktree command starts in that
checkout, and its request names it, for example:

```json
{"version":1,"command":"show","worktree":"/local/checkout","input":null}
```

It prints one JSON object and exits, with either a `view` or an `error`:

```json
{"version":1,"view":{"title":"Review","text":"One result","rows":[{"group":"Checks","label":"Local check","detail":"Passed"}]}}
```

Rows can contain `actions` with `command`, `label`, and `input`. The named
command must appear in that provider's manifest. The host keeps the originating
checkout rather than trusting a replacement from row data. The request limit
is 32 KiB, the reply limit is 1 MiB, and the process deadline is eight seconds
unless the command sets `timeout_seconds` (1–60). Every limit is listed in the
[instrument reference](instruments.md#limits).
Closing a view cancels read requests; confirmed writes are not interrupted
just because their view closes. Command output cannot move terminal focus or
send keystrokes. Plugin registration and invocation do not change the existing
[local publication and attention socket](protocol.md).

A row can also include a `graph` cell, laid out by the plugin, and `marks`
([the standard](plugins.md#the-reply)); or `lanes`, a list of graph topology
lines using spaces, `*`, `|`, `/`, `\`, `-`, `_`, and `.`, which the host draws
in an aligned gutter. The Git plugin lays out commits and parents with
`kajo::graph::layout`: lanes keep their column, the first-parent line stays
left, each lane keeps one of six tones, and past 16 columns the graph narrows
and counts what it left out instead of breaking. Selecting a node opens that
row's commit action, just like selecting a normal list item.

## Git details that keep the workbench honest

Use `git status --porcelain=v2 -z --branch` for structured status. Untracked
directories are expanded to files; submodule changes are excluded. Reuse the
existing read-only guardrails (no pager, external diff, textconv, interactive
prompts, or lazy fetch). Verify that each supported read does not invoke
repository-configured helpers, including worktree filters, or do network I/O.
Keep machine output separate from diagnostics, drain both streams under limits,
and never parse a truncated record as a good one.
Use literal path arguments after `--`; never round-trip a lossy display name
into a Git invocation. If a path cannot be represented in the first wire
format, report it as unsupported rather than acting on a different path.

Resolve a selected hash to a unique full object ID in the chosen checkout and
verify it's a commit. Handle detached and unborn HEAD explicitly. For history,
start with a bounded window (200 commits; **Show older commits** doubles it, up
to 900) of every local branch and worktree HEAD, with visible ref labels and
Git's parent edges. Keep off-screen parents distinguishable from roots. If
Git's output passes 768 KiB, keep the whole records read and mark the view
partial.
Load diffs separately, with an explicit size cap. A status refresh is a snapshot,
not a lock on the checkout; concurrent shell or agent edits are normal. Refresh
explicitly in the first release, rather than watching every checkout in the
background.

## Implementation slices and follow-ups

1. **Review one worktree.** Add one public manifest, the bundled Git executable,
   the shared command runner, and the native list/text renderer. Wire Git status
   → selected staged or unstaged diff on macOS and Linux. Keep existing review
   and inspector behavior until the new path is usable. This slice has no graph,
   index writes, network operations, or Git-hosting integration.
2. **Make the route reusable.** Add palette shortcut editing and the terminal
   selection route to commit details. Run a tiny independent provider through
   the same manifest, runner, renderer, and shortcut editor without adding a
   plugin-specific path to either desktop. Have a hanging provider time out while
   the operator continues typing and switching tabs.
3. **Make history worth opening.** The native list shows a graph Kajo lays out
   itself, in the theme's lane colours, for every local branch and worktree,
   200 commits at a time. It uses the same commit details for a graph row and a
   selected terminal hash. Parents outside the window are labeled. There is no
   remote fetch.
4. **Add explicit writes only after review feels right.** Start with Stage File
   and Unstage File. Confirm the checkout and target when needed, revalidate the
   intended operation against current state, let Git handle locking, and refresh
   from Git after the operation. Use a separate write path; do not reuse the
   read-only runner's overrides as a way to bypass signing or hooks for future
   commits. Leave branch switching, commit, push, history rewriting, and remote
   hosting for separate slices.

Use real temporary Git repositories as ground truth. Include two linked
worktrees, one file with both staged and unstaged edits, a rename, an untracked
path, an unusual filename, an unborn branch, a detached HEAD, and an ambiguous
or missing commit selection. Compare the presented state to Git. On each OS,
exercise the palette, diff selection, focus return, and cancellation in the
running app. Measure responsiveness while a Git command or unrelated plugin is
busy; the workbench is optional, so opening a plain terminal must not need to
start it or run a Git command.
