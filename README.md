![Kajo — an open terminal workbench. The Speaking Machine above a red cursor block. Computing as a craft.](assets/branding/github/readme-header.svg)

# Kajo

**Your shell. Your instruments.**

Kajo is an open, extensible terminal workbench for macOS and Linux. The shell
stays primary. Independent tools can put structured results alongside it in
native views, without taking over the terminal or its input.

Open a checkout, run tests or an agent, then inspect a commit, a file, or a
JSON result and return to the same prompt. Kajo keeps the worktree in view so
you know which checkout a command acts on. A tool can publish a result or
ask for attention; you decide when to look and what to run next.

**Local by design. Pluggable by architecture. Under your control.**
No daemon, account, or cloud service is required. Agents and False Systems
integrations are optional.

[Install](#install) · [Quick start](#quick-start) · [Plugins](#plugins) ·
[Direction](#direction) · [Build and contribute](#build-and-contribute)

![Kajo's Git History panel on Linux showing the checkout, branch, four commits, and a merge.](assets/branding/screenshots/linux-git-history.png)

*Native Git history for a local demo checkout.*

## Install

Build from source with [the commands below](#build-and-contribute), or use
an archive built for your OS and CPU with `make package`. The standalone
`kajo` CLI is included. You do not need Ghostty installed.

- **macOS 14 or later:** Extract the archive. Move `Kajo.app` into
  `~/Applications` and put `kajo` on your `PATH`, for example in
  `~/.local/bin`. Drag `Kajo.app` to the Dock to keep it there, or type
  `kajo` in a shell. The bundle is ad hoc signed, not notarized.
- **Linux:** Install GTK 4 and VTE GTK 4 (0.76 or later). On Ubuntu 24.04 the
  VTE runtime package is `libvte-2.91-gtk4-0`; on Fedora it is
  `vte291-gtk4`. Extract the archive under `~/.local` and launch Kajo
  from your application menu or type `kajo` in a shell.
  Keep `~/.local/bin` on the desktop session's `PATH` for the menu entry.

Git is required for worktree registration and commit inspection. Path metadata
and JSON inspection do not require it.

## Quick start

Launch Kajo from your application menu or run `kajo open` (or just `kajo`).
Try one checkout, two shells, and a Git view. No agent required.

1. **Pick a checkout.** Open the palette with **⌘K** on macOS or
   **Ctrl+Shift+K** on Linux. Use **Workshop** to register an existing Git
   checkout, then **Open Worktree Shell** to open it.
2. **Split it.** Press **⌘D** or **Ctrl+Shift+D**. Both panes start from
   the same worktree, with separate shells and scrollback. Try `git status`
   in one while the other stays free for a longer job.
3. **Look, then get back to work.** Click **Git Graph** at the top of the window.
   It opens history from the focused shell's checkout. Browse the graph,
   then press **Esc** while the Git view has focus to return to the shell.
   Both shells keep running.

| In the terminal | macOS | Linux |
| --- | --- | --- |
| Find text in scrollback | **⌘F** | **Ctrl+Shift+F** |
| Open a worktree shell in a new tab | **⌘T** | **Ctrl+Shift+T** |
| Split the current tab | **⌘D** | **Ctrl+Shift+D** |
| Focus the other pane | **⌘⌥O** | **Ctrl+Shift+O** |
| Widen / narrow the active pane | **⌘⌥= / ⌘⌥−** | **Ctrl+Alt+= / Ctrl+Alt+−** |
| Close the active pane | **⌘W** | **Ctrl+Shift+W** |
| Inspect selected commit | **⌘⇧I** | **Ctrl+Shift+I** |
| Review working changes | **⌘⇧R** | **Ctrl+Shift+R** |
| Jump to the next attention request | **⌘⇧N** | **Ctrl+Shift+N** |

Find searches the active pane's in-memory scrollback. **Enter** and
**Shift+Enter** move through matches; **Esc** returns to the shell.

Drag the divider or use the pane shortcuts. Closing one pane leaves the
other shell running. To label a live tab, choose **Rename Tab** from the
command palette. Its name covers both panes and overrides shell titles.
Clear the name to return to the automatic title.

## Workflows

### Put an agent in the right worktree

Choose **Start Agent** from a worktree tab, review the branch and worktree,
and choose Codex or Claude Code. This requires Toimija and the selected agent
on Kajo's `PATH`. **Agent Sessions** shows Toimija's reported state; agents
started elsewhere cannot be attached to Kajo. A hook in a supported tab can
call `kajo attention 'Review ready'`; **Next Attention** jumps to that tab
only when you ask. The palette also exposes optional Ohjaa, Sykli, and Vessa
views; missing tools are reported rather than installed.

### Plugins

Turn a command you already use into a palette action. From a shell with
`kajo` on your `PATH`, run:

```sh
kajo plugin add short-status "Short Git Status" --worktree -- /usr/bin/git status --short
kajo plugin list
```

Click **Plugins → Add Command…** to give a local executable a name and choose
whether it receives the active worktree or selected text. For a first command,
choose `/usr/bin/git`, enter `status` and `--short` on separate argument lines,
and select **Active worktree**. Adding it does not run it.

Use **Import Manifest…** to review and register a structured plugin, or
**Manage Plugins…** to remove a registration without deleting its executable.
For the CLI example above, reopen **Plugins** from a worktree tab and choose
**Short Git Status**. No restart is needed. The command runs in that worktree
and returns text. Use `kajo plugin remove short-status` to remove it.
`kajo plugin list` shows your plugins; bundled Git does not appear in the list.

For a richer tool, use the same [JSON plugin contract](docs/git-plugin.md#public-plugin-contract)
as the bundled Git provider. A separate process can return a native table,
tree, or graph with follow-up actions. Start with one command; add structure
when there is something useful to inspect.

### Give structured output a native view

With the app open, run these from a Git checkout:

```sh
kajo inspect commit "$(git rev-parse --short HEAD)" "$PWD"
kajo inspect path README.md "$PWD"
printf '%s\n' '{"checks":["build","test"],"passed":true}' | kajo view json
```

A successful publication updates the inspector without moving keyboard
focus. If a Git view or Workshop is using the macOS sidebar, the publication
waits until that view closes. **Back to Terminal** returns to the originating pane if it is still
open. Invalid requests leave the current view alone. The path inspector shows
metadata; for a bounded UTF-8 preview, select a relative path or a compiler
location such as `src/lib.rs:42:7` and choose **Open File Reference** in the
palette. Kajo resolves it inside that pane's worktree and highlights line 42.

### Review a checkout with the Git plugin

**Git Graph** follows the focused local shell, including after you `cd` into
another checkout. It starts at that worktree's HEAD; select a commit and
press **Enter** to open its details. If Kajo cannot find a worktree in that
shell, it asks which folder to use. For staged, unstaged, conflicted, and
untracked paths, click **Plugins** and choose **Git: Review Worktree**.

Stage and unstage operate on one file after confirmation. Kajo does not fetch,
commit, or push from the workbench.

To inspect a commit from a worktree tab, run `git log --oneline`, select a hash,
and choose **Inspect Here**. Check the worktree in the confirmation before
proceeding.

![Kajo on Linux showing a Git commit and the real diff from a local demo worktree.](assets/branding/screenshots/linux-commit-inspector.png)

*Commit inspection in the GTK application. A local `kajo inspect commit`
request opened the commit from a disposable Git worktree.*

## Direction

Kajo takes Unix's independent, composable tools and puts them in a coherent
working environment, an idea shared with Plan 9 and Acme. Extensibility
belongs at the center, as it does in Emacs, but the live shell remains the
place you work.

The next milestone is making the [plugin protocol](docs/git-plugin.md#public-plugin-contract)
simple enough for someone outside False Systems to build an instrument in an
afternoon. A test report, database query, build graph, or trace should be able
to come from an independent executable and open in a native view. Bundled Git
is one working example; those other instruments are possibilities, not
requirements for using Kajo.

## Architecture

![Native Kajo connects a terminal to a local shell and worktree. The CLI sends inspections to the Rust core over a Unix socket; the core provides the native inspector model.](assets/branding/diagrams/local-machine.svg)

The macOS app is Swift with **SwiftTerm**; the Linux app is Rust with
**GTK 4 and VTE GTK 4**. Both use the Rust core for local workspace data
and inspector requests. The CLI uses an [authenticated Unix socket](docs/protocol.md)
to publish to the running app. Plugins run as separate processes.

Kajo has no account, network listener, daemon, or terminal recording.
It owns the local PTYs it opens. Closing the app does not detach those
shells, and restoring a workspace does not restart commands.

## Configuration

- **Shell:** `SHELL` selects the executable; the fallback is zsh, or
  `/bin/sh` on Linux when zsh is unavailable. Kajo uses JetBrains Mono
  when installed and the platform monospace otherwise.
- **Shortcuts:** Highlight a palette command and use **Set Shortcut**,
  **Clear Shortcut**, or **Use Default**.
- **Workspace data:** Defaults to `~/Library/Application Support/Kajo/`
  on macOS and `${XDG_DATA_HOME:-$HOME/.local/share}/kajo/` on Linux.
  For a separate workspace, set `KAJO_DATA_DIR` to a dedicated absolute
  directory for both the app and the CLI; see the [socket rules](docs/protocol.md).
- **macOS renderer:** Kajo prefers SwiftTerm's Metal renderer when available.
  Set `KAJO_RENDERER=cpu` to compare with Core Graphics.

## Build and contribute

Use the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml).
macOS needs Apple Command Line Tools with Swift 6.2 or later. Linux needs
`pkg-config` and the GTK 4 and VTE GTK 4 development packages:
`libgtk-4-dev` and `libvte-2.91-gtk4-dev` on Ubuntu 24.04;
`gtk4-devel` and `vte291-gtk4-devel` on Fedora.

```sh
make build        # Native app and CLI under .build/
make run          # Launch Kajo
make cli          # Standalone CLI without Swift or GTK
make package      # Archive the current target OS and architecture
make test         # Rust core and Git plugin; Swift harness on macOS
make test-desktop # Run in a graphical session
```

Use `make test-terminal` on macOS. On Linux, use
`xvfb-run -a make test-terminal` with Xvfb, xdotool, zsh, and Vim.
The Linux probe exercises X11, not Wayland. See the
[contributor guide](AGENTS.md), [terminal notes](docs/terminal.md), and
[visual design guide](DESIGN.md).

## Project status and licence

Kajo is under active development. The workflows above are implemented;
[the founding directive](FOUNDING.md) records the longer design, including
ideas that do not ship today. Kajo is available under the [MIT licence](LICENSE).

**Computing as a craft.** A **False Systems** project.
