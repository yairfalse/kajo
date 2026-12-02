# Kajo plugins: the standard

**Status:** proposed design, 2026-12-02. Not built yet. Once agreed and built,
this replaces the [public plugin contract](git-plugin.md#public-plugin-contract)
and is what the first release ships. [Write an instrument](instruments.md)
stays the how-to.

## The idea

Any tool connects to Kajo with one manifest file. Git and Workflow are the
first two plugins, and they follow the same standard as anyone else's: no
plugin ID, command ID or tool name is written into Kajo's code.

A tool connects in one or both directions:

- **Kajo runs the tool: a plugin.** The person picks a command; Kajo runs
  the tool's program with one JSON request and draws its reply. This
  document.
- **The tool tells Kajo: a publication.** Any program in a Kajo shell can
  call `kajo view json`, `kajo inspect commit|path` or `kajo attention`,
  with no registration. See [the protocol](protocol.md); unchanged.

## What a plugin is

One manifest file and one program. The manifest names the commands and what
each needs; the program answers. A tool can be its own plugin (a manifest
that runs `sykli status`), or ship a small program that speaks the JSON
reply.

## Where Kajo finds plugins

1. **Bundled:** the manifests in this repository's `plugins/` folder,
   `git.json` and `workflow.json`, built into Kajo. Their programs,
   `kajo-git` and `kajo-workflow`, are installed beside `kajo`.
2. **Yours:** one manifest file per plugin in the `plugins` folder of Kajo's
   data folder (`~/Library/Application Support/Kajo/plugins` on macOS,
   `~/.local/share/kajo/plugins` on Linux). `kajo plugin add manifest.json`
   shows what it would register; `--apply` copies it there. `kajo plugin
   remove <id>` deletes it. A tool's installer can do the same.
3. **Off:** `kajo plugin disable <id>` and `enable <id>`, one list for
   bundled plugins and yours. Shortcuts are kept while a plugin is off.

Kajo reads plugins at launch and when **Plugins** opens. It never loads a
manifest from a checkout. A plugin ID is unique across both folders; yours
cannot take a bundled one. `kajo plugin list` shows every plugin, on or off,
with the commands it offers and any tool it could not find.

## The manifest

```json
{
  "version": 1,
  "id": "sykli",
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

What is new against today's manifest:

| Field | Meaning |
| --- | --- |
| `executable` | An absolute path, or a bare name that Kajo finds: beside `kajo`, then on `PATH`, then in `~/.local/bin`, `~/.cargo/bin`, `/opt/homebrew/bin` and `/usr/local/bin`. A plugin whose program is not found is listed as missing, not offered. |
| `commands[].arguments` | Added after the manifest's `arguments`, so one manifest covers a tool's several text commands. |
| `requires` (manifest or command) | Other tools the plugin reads, found the same way. A command is offered only when its tools are found; a JSON plugin receives their paths in the request's `tools`. |
| `environment` | Names of variables Kajo passes when they are set, besides `HOME`, `LANG`, `LC_ALL` and `TMPDIR`. Names starting with `KAJO_` are refused. |
| `commands[].pinned` | The command also gets a button in the title bar, like **Git Graph** today. One per plugin; Kajo shows at most three, bundled first, and the rest stay in the palette. |

Everything else (`context`, `hidden`, `confirm`, `timeout_seconds`, the
limits) stays as it is.

## The request (JSON plugins)

```json
{"version": 1, "command": "proof", "worktree": "/abs/checkout", "input": null,
 "tools": {"sykli": "/Users/me/.local/bin/sykli"}}
```

`tools` is new: each tool the command requires, by absolute path.

## The reply

A JSON plugin's view gains two optional fields:

- `partial`: why the view may be incomplete. Kajo shows it above the view,
  the same way for every plugin.
- `compact`: show `text` as a one-line summary above the rows and keep each
  row to one or two lines, as Git's History and Review do today.

A text plugin's exit code means the same for every tool: 0 shows stdout; 4
shows stdout marked partial, with stderr above it; anything else is an error
with stderr. Rows, lanes, groups and row actions are unchanged.

## Which worktree a command gets

Every `worktree` command follows the focused shell: its current folder as
the operating system reports it (never from terminal output), then the
shell's registered worktree, then Workshop's selection. Outside a checkout,
Kajo offers the repositories you are working in, with **Choose Folder…**
last. A worktree view has a **Repositories** button to switch in place. Today
only Git Graph does this.

## Running a plugin

Unchanged: Kajo runs the program directly, never through a shell, in its own
process group, which Kajo stops whole at the deadline or when the view
closes. The environment is minimal plus what the manifest names. Plugins are
trusted same-user programs; a reply is data, never code.

## The bundled plugins

- **Git** (`kajo.git`, `kajo-git`): Review Worktree, History (pinned: the
  Git Graph button), Inspect Selected Commit, and its hidden row commands.
- **Workflow** (`kajo.workflow`, `kajo-workflow`): Toimija: Sessions,
  Sykli: Proof Status, Ohjaa: Briefing and Vessa: Token Usage, each
  requiring its tool. Its program reads tool paths from the request instead
  of finding them itself.

Either could be written outside this repository with the same result.

## What changes

- `plugins.json` is gone: each registration is a file in `plugins/`. No
  conversion; register again with `kajo plugin add`.
- `"disable_bundled_git": true` becomes `kajo plugin disable kajo.git`.
- Every `kajo.git` check in both desktops goes. Git Graph comes from
  `pinned`, its layout from `compact`, its worktree from the shared rule
  above. A test fails if a bundled plugin's ID appears in Kajo's code.
- The schemas, fixtures and docs follow. The format stays version 1:
  nothing has been released.

## Built in for now, plugins later

**Start Agent** and **Agent Sessions** stay built in. They open shells and
span every worktree, which plugins cannot yet do. They can move into
Workflow once plugins get app actions.

## Not in the first release

- App actions from a reply: open a file, open a shell at a path, copy,
  request attention. A reply must never run code, so this needs its own
  trust design.
- Tables and trees in replies.

## Decisions

1. A manifest in the plugins folder is live, with no separate enable step.
   That is what lets a tool connect with one file. *Proposed: yes.*
2. Every worktree command follows the focused shell, as Git Graph does.
   *Proposed: yes.*
3. The standard ships as version 1. *Proposed: yes.*
4. App actions, and with them Start Agent as a plugin, come after the first
   release. *Proposed: yes.*
