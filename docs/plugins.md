# Kajo plugins: the standard

Any tool connects to Kajo with one manifest file. Git and Workflow are the
first two plugins, and they follow the same standard as anyone else's: no
plugin ID, command ID or tool name is written into Kajo's code, and a test
fails if one is. [Write an instrument](instruments.md) is the how-to, with
every limit; the [contract schemas](../contract) are its executable form.

A tool connects in one or both directions:

- **Kajo runs the tool: a plugin.** The person picks a command; Kajo runs
  the tool's program and draws what it answers. This document.
- **The tool tells Kajo: a publication.** Any program in a Kajo shell can
  call `kajo view json`, `kajo inspect commit|path` or `kajo attention`,
  with no registration. See [the protocol](protocol.md).

## What a plugin is

One manifest file and one program. The manifest names the commands and what
each needs; the program answers, either as text (`"output": "text"`) or with
one JSON reply: a view of text and rows, or an error. A tool can be its own
plugin, with a manifest that runs `sykli status`, or ship a small program
that speaks the JSON reply.

## Where Kajo finds plugins

1. **Bundled:** the manifests in this repository's `plugins/` folder,
   `git.json` and `workflow.json`, built into Kajo. Their programs,
   `kajo-git` and `kajo-workflow`, are installed beside `kajo` and found only
   there, so a newer Kajo never runs an older plugin left elsewhere.
2. **Yours:** one manifest per plugin in the `plugins` folder of Kajo's data
   folder (`~/Library/Application Support/Kajo/plugins` on macOS,
   `~/.local/share/kajo/plugins` on Linux), named `<id>.json`. `kajo plugin
   import manifest.json` shows what it would register and `--apply` copies
   it there; `kajo plugin add` writes one for a single text command; `kajo
   plugin remove <id>` deletes it. A tool's installer can copy its manifest
   there too: a manifest in the folder is live.
3. **Off:** `kajo plugin disable <id>` and `enable <id>`, one list for
   bundled plugins and yours, kept in `disabled-plugins.json`. Shortcuts are
   kept while a plugin is off.

Kajo reads plugins at launch and when **Plugins** opens, and never loads a
manifest from a checkout. Your plugins cannot take a bundled or reserved ID.
A manifest Kajo cannot use is skipped and named, with how to fix or remove
it, in the status line and by `kajo plugin list`; every other plugin still
loads. `kajo plugin list` shows every plugin, on or off, with the commands it
offers and what Kajo could not find, and exits 4 when it could list only in
part.

## The manifest

```json
{
  "version": 1,
  "id": "example.sykli",
  "label": "Sykli",
  "executable": "sykli",
  "output": "text",
  "environment": ["SYKLI_HOME"],
  "commands": [
    {"id": "status", "label": "Sykli: Status", "context": "worktree",
     "arguments": ["status"], "timeout_seconds": 20}
  ]
}
```

| Field | Meaning |
| --- | --- |
| `executable` | An absolute path, or a program name that Kajo finds beside `kajo`, then on `PATH`, then in `~/.local/bin`, `~/.cargo/bin`, `/opt/homebrew/bin` and `/usr/local/bin`. A plugin whose program is not found is listed as missing and not offered. |
| `arguments`, `commands[].arguments` | Literal arguments: the manifest's, then the command's, so one manifest covers a tool's several commands. |
| `requires` (manifest or command) | Other tools the plugin reads, found the same way. A command is offered only when Kajo finds them all; one that is missing a tool stays a valid row-action target and says which tool is missing when run. A JSON plugin receives the paths in the request's `tools`. |
| `environment` | Variables Kajo passes when they are set, besides `HOME`, `LANG`, `LC_ALL` and `TMPDIR`. `PATH` stays Kajo's fixed one, and a `KAJO_` name is refused. |
| `commands[].context` | `none`, `worktree`, `selection` or `worktree_selection`: what Kajo sends. |
| `commands[].pinned` | The command also gets a button in the title bar, like **Git Graph**. One per plugin; Kajo shows at most three: Git and Workflow, then yours, then Machines. The rest stay in the palette. |
| `commands[].hidden`, `confirm`, `timeout_seconds` | Leave it out of the palette for row actions; ask before each run; stop it after 1–60 seconds (8 by default). |

## The request (JSON plugins)

```json
{"version": 1, "command": "proof", "worktree": "/abs/checkout", "input": null,
 "tools": {"sykli": "/Users/me/.local/bin/sykli"}}
```

`tools` holds each tool the command requires, by absolute path, and is
absent when it requires none.

## The reply

A view has a `title`, `text` and `rows`, and two optional fields any plugin
can use:

- `partial`: why the view may be incomplete. Kajo shows it above the view,
  the same way for every plugin.
- `compact`: show `text` as a one-line summary above the rows and keep each
  row to one or two lines, as Git's History and Review do.
- `focus`: the index of the row selected when the view opens, as Git Graph
  selects your HEAD wherever newer commits put it. The first row when absent.

A row can carry two more things any plugin can use:

- `marks`: up to six short words beside the label, each with a `tone`:
  `plain`, `quiet` (secondary or unknown), `good` (done, proven), `warn`
  (needs a look), `bad` (failed, blocks) or `accent` (where you are, or a
  name to find). Kajo draws each in its role colour from the theme, always
  as the words themselves, so colour never carries the meaning alone. A row
  with marks, like one beside a graph, reads as a name: its label is drawn
  in the interface font, where other labels are monospace, as paths and
  code are. Beside a graph the marks come before the label, as git prints a
  commit's names before its subject; elsewhere they follow it, so labels
  line up.
- `graph`: a laid-out graph cell: the row's `node`, the lines that come down
  into it (`up`), the lines it sends down (`down`), the lines that pass by in
  their column (`pass`), each a `{"col", "tone"}`, and `more`, how many lanes
  were left out. Kajo draws tone *n* in the theme's lane colour *n*. A Rust
  plugin can let `kajo::graph::layout` lay out its commits and parents, as
  Git Graph does; any other plugin can lay out its own. A view's rows use
  `lanes` (ASCII, as `git log --graph` prints it) or `graph` cells, not both.

A text plugin's exit code means the same for every tool: 0 shows stdout; 4
shows stdout marked partial, with what it said on stderr; anything else is
an error with stderr. Rows, groups, graph cells, lanes, marks and row actions
are unchanged; rows drawn beside a graph read as names rather than code.

## Which worktree a command gets

A `worktree` command starts in the focused shell's checkout: the folder
its process is in, as the operating system reports it (never from terminal
output). If that folder is outside a checkout, Kajo offers the repositories
you are working in, with **Choose Folder…** last. With no shell to follow,
it uses the registered worktree or Workshop's selection, then the same
choice. Each such view has a **Repositories** button to switch in place; a
command that asks before each run asks again on macOS and is not switched
in place on Linux. A `worktree_selection` command uses the selection's own
terminal.

The shipped **Git Graph** is the exception: it follows checkout changes
after opening. When the shell is outside Git or its directory can't be read,
it shows **Projects** rather than assuming a registered checkout is still
current. This background behavior isn't a plugin manifest capability.

## Running a plugin

Kajo runs the program directly, never through a shell, in its own process
group, which Kajo stops whole at the deadline or when the view closes. The
environment is minimal plus what the manifest names. Plugins are trusted
same-user programs; a reply is data, never code. A desktop runs a command by
plugin ID and the stamp the core gave it when the plugins loaded, so a
plugin removed or changed since is not run under its old registration.

## The bundled plugins

- **Git** (`kajo.git`, `kajo-git`): Review Worktree, Git Graph (pinned),
  Inspect Selected Commit, and its hidden row commands.
- **Workflow** (`kajo.workflow`, `kajo-workflow`): Toimija: Work (pinned),
  Toimija: Sessions, Sykli: Proof Status (with Review Findings for each
  branch), Sykli: Proof for Selected Commit, Ohjaa: Knowledge, Ohjaa:
  Briefing, Vessa: Digest and Vessa: Token Usage, each requiring its tool and
  passed `TOIMIJA_STATE_DIR` and the XDG folders.

- **Machines** (`kajo.machines`, `kajo-workflow`): Open Work (pinned),
  what [`kajo work --all`](workspaces.md#open-work-on-every-machine)
  shows. It is passed `SSH_AUTH_SOCK`, `TOIMIJA_STATE_DIR` and the
  XDG folders.

Git and Workflow could be written outside this repository with the same result.
Machines reads a list in Kajo's own data folder, so Kajo passes its bundled
programs `KAJO_DATA_DIR` when that is set. No other plugin is told.

## Built in for now

**Start Agent** and **Agent Sessions** stay built in: they open shells and
span every worktree, which plugins cannot yet do. They can move into
Workflow once plugins get app actions.

## Not yet

- App actions from a reply: open a file, open a shell at a path, copy,
  request attention. A reply must never run code, so this needs its own
  trust design.
- Tables and trees in replies.

## Decided

On 2026-12-02: a manifest in the plugins folder is live with no separate
enable step; every worktree command follows the focused shell; the standard
ships as version 1, since nothing had been released; app actions, and Start
Agent as a plugin, come after the first release. `plugins.json` and
`disable_bundled_git` were dropped with no conversion: register again with
`kajo plugin import`.
