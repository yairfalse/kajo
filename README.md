![kajo — native terminal and Git workbench for macOS and Linux. The Speaking Machine above a red cursor block. Computing as craft.](assets/branding/github/readme-header.svg)

# Kajo

Kajo is a native terminal and Git workbench for macOS and Linux. It opens
straight into your shell. When something in that shell needs a closer look,
you can inspect it in the app without copying it to another tool.

**Computing as craft.**

[Install](#install) · [Quick start](#quick-start) · [Workflows](#workflows) ·
[Architecture](#architecture) · [Build and contribute](#build-and-contribute)

## A shell with an instrument panel

Git already knows the history. Your shell already knows how to run the tools.
Kajo lets those tools keep their jobs. It adds native views for commits,
changes, paths, and structured output, and ties commands to the worktree
you selected rather than guessing from what scrolled past.

- **Terminal.** Local shell tabs, live titles, text zoom, and literal
  scrollback search. The first tab works without a project or an agent.
- **Worktrees.** Register local checkouts in Workshop and open a shell in the
  one you mean to use. Review a worktree's changes or browse its commit graph.
- **Inspection.** Select a hash or relative path in a worktree tab, or publish
  a commit, path, or JSON from the CLI. The app renders a native view.
- **Agents and tools.** Optionally start Codex or Claude Code through Toimija.
  A hook can mark a tab for attention without taking focus. External commands
  can add palette actions and return text or native structured views.

## In use

![Kajo on Linux showing a Git commit and the real diff from a local demo worktree.](assets/branding/screenshots/linux-commit-inspector.png)

*Commit inspection in the GTK application. A local `kajo inspect commit`
request opened the commit from a disposable Git worktree.*

## Install

Build from source with [the commands below](#build-and-contribute), or use
an archive built for your OS and CPU with `make package`. The standalone
`kajo` CLI is included. You do not need Ghostty installed.

- **macOS 14 or later:** Extract the archive. Move `Kajo.app` into
  `~/Applications` and put `kajo` on your `PATH`, for example in
  `~/.local/bin`. The bundle is ad hoc signed, not notarized.
- **Linux:** Install GTK 4 and VTE GTK 4 (0.76 or later). On Ubuntu 24.04 the
  VTE runtime package is `libvte-2.91-gtk4-0`; on Fedora it is
  `vte291-gtk4`. Extract the archive under `~/.local` and launch Kajo
  from your application menu or run `~/.local/bin/kajo-desktop`.
  Keep `~/.local/bin` on the desktop session's `PATH` for the menu entry.

Git is required for worktree registration and commit inspection. Path metadata
and JSON inspection do not require it.

## Quick start

1. **Open Kajo.** The first tab starts a local shell in your home directory.
2. **Open the palette.** Press **⌘K** on macOS or **Ctrl+Shift+K** on Linux.
   Choose **Open Worktree Shell** for a checkout, or **Workshop** to register it.
3. **Inspect a commit.** Run `git log --oneline`, select a hash in the
   worktree tab and choose **Inspect Here**. Check the worktree in the
   confirmation before proceeding.

| In the terminal | macOS | Linux |
| --- | --- | --- |
| Find text in scrollback | **⌘F** | **Ctrl+Shift+F** |
| Open a worktree shell in a new tab | **⌘T** | **Ctrl+Shift+T** |
| Inspect selected commit | **⌘⇧I** | **Ctrl+Shift+I** |
| Review working changes | **⌘⇧R** | **Ctrl+Shift+R** |
| Jump to the next attention request | **⌘⇧N** | **Ctrl+Shift+N** |

Find searches the active tab's in-memory scrollback. **Enter** and
**Shift+Enter** move through matches; **Esc** returns to the shell.

## Workflows

### Follow changes without leaving the checkout

Use **Git: Review Worktree** to inspect staged, unstaged, conflicted, and
untracked paths. Stage and unstage operate on one file after confirmation.
Use **Git: History** to follow branch and merge lanes; Kajo does not fetch,
commit, or push from the workbench.

![Kajo's Git History panel showing four commits, two lanes, and a merge.](assets/branding/screenshots/linux-git-history.png)

*Native history for the same demo repository, showing a real merge.*

### Give structured output a native view

With the app open, run these from a Git checkout:

```sh
kajo inspect commit "$(git rev-parse --short HEAD)" "$PWD"
kajo inspect path README.md "$PWD"
printf '%s\n' '{"checks":["build","test"],"passed":true}' | kajo view json
```

A successful publication replaces the inspector. Invalid requests leave the
current view alone. The path inspector shows metadata; for a bounded UTF-8
file preview use the palette's **Open File Reference** from a worktree tab.

### Put a shell tool on the palette

```sh
kajo plugin add short-status "Short Git Status" --worktree -- /usr/bin/git status --short
```

Restart Kajo after adding or removing a plugin. Plain commands return text.
Interactive providers can use the [JSON plugin contract](docs/git-plugin.md#public-plugin-contract)
to provide tables, trees, graphs, inspections, and follow-up actions.

### Put an agent in the right worktree

Choose **Start Agent** from a worktree tab, review the branch and worktree,
and choose Codex or Claude Code. This requires Toimija and the selected agent
on Kajo's `PATH`. **Agent Sessions** shows Toimija's reported state; agents
started elsewhere cannot be attached to Kajo. A hook in a supported tab can
call `kajo attention 'Review ready'`; **Next Attention** jumps to that tab
only when you ask. The palette also exposes optional Ohjaa, Sykli, and Vessa
views; missing tools are reported rather than installed.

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

A **False Systems** project.
