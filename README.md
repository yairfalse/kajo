![Kajo — an open terminal workbench. The Speaking Machine above a red cursor block. Computing as a craft.](assets/branding/github/readme-header.svg)

# Kajo

**Your shell. Your instruments.**

Kajo is an open, extensible terminal workbench for macOS and Linux. The shell
stays primary. Independent tools can publish structured results to native
views alongside it without moving keyboard focus. Kajo works locally, with
no daemon, account, or cloud service. Agents are optional.

With the `kajo` CLI on your `PATH`, run this in Kajo’s shell:

```sh
printf '%s\n' '{"checks":["build","test"],"passed":true}' | kajo view json
```

![Kajo on Linux showing a shell pipeline and its native JSON inspector side by side.](assets/branding/screenshots/linux-json-instrument.png)

*An ordinary pipeline sends a sample check result to Kajo’s native JSON inspector. The shell keeps keyboard focus.*

[Philosophy](#philosophy) · [Install](#install) · [Quick start](#quick-start) · [Instruments & plugins](#instruments--plugins) ·
[Agent workflows](#agent-workflows) · [Contributing](#contributing)

## Philosophy

Unix tools compose because they can exchange data without owning the program
that consumes it. Kajo brings that idea to the interface: a tool can publish
a result to a running workbench or answer a request from the palette. The
tool produces data; Kajo presents it; you decide what happens next.

Plan 9 and Acme showed what a coherent working environment can offer without
absorbing every tool into one program. Emacs treats extensibility as a
property of the environment itself. Kajo follows those ideas while keeping
the live shell as the place you work. A checkout is context for a command,
not permission to run it.

## Install

Today, [build from source](#contributing). From the checkout, `make run`
builds and launches Kajo. To install a local copy, use `make install` or
create an archive for your OS and CPU with `make package`. Both include
the standalone `kajo` CLI. You do not need Ghostty installed.

To try the CLI before installing, use `./.build/kajo` from the checkout or
its absolute path from another directory.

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

**Planned distribution:** prebuilt downloads on GitHub Releases, Homebrew
installation on macOS, and DEB and RPM packages on Linux. These options are
not available yet.

## Quick start

1. **Open Kajo.** Launch it from the application menu or run `kajo open`.
   Try the [JSON pipeline above](#kajo) in the shell that opens.
2. **Open a working folder.** Press **⌘K** on macOS or **Ctrl+Shift+K** on
   Linux to open the palette. Choose **Open Directory Shell** for any
   folder, or **Open Worktree Shell** for a Git checkout. Use **Workshop**
   if you want to register a checkout for later.
3. **Look, then get back to work.** Click **Git Graph** to see history from
   the focused shell’s checkout. Outside a checkout, Kajo lists the
   repositories in your open shells and workspaces instead. Press **Esc**
   with the graph focused to close it and return to the shell.

See the [keyboard shortcuts](docs/shortcuts.md) for splitting, searching, and
working with tabs. Use **Terminal Settings** in the command palette to change
fonts, colours, scrollback, or the shell used by new panes. See
[installation and removal](docs/install.md) and [configuration](docs/configuration.md).

Open **Return** from the palette when you want to see what was published
while you were away, compare Git revisions, or leave a note for yourself.
See [workspace context and privacy](docs/return.md).
Use [Workspaces](docs/workspaces.md) to reopen a recent folder, switch between
live shells, or save a named layout for later.

## Instruments & plugins

### Publish from the shell

`kajo view json` reads standard input. Any program that writes JSON can use
it without registering a plugin. From a Git checkout, you can also publish
a commit or a file reference:

```sh
kajo inspect commit "$(git rev-parse --short HEAD)" "$PWD"
kajo inspect path README.md "$PWD"
```

A valid result updates the inspector without moving keyboard focus. If Git
or Workshop is using the macOS sidebar, the result waits. Invalid requests
leave the current view alone. To preview a file at a compiler location, select
a reference such as `src/lib.rs:42:7` in a worktree pane and choose **Open
File Reference**.

### Register a command

Turn a command you already use into a palette action:

```sh
kajo plugin add short-status "Short Git Status" --worktree -- /usr/bin/git status --short
```

From a worktree tab, open **Plugins** and choose **Short Git Status**.
Kajo runs the executable in that checkout and displays its text output.
You can also use **Plugins → Add Command…** to enter the executable and
arguments. Registering a command does not run it.

For a structured instrument, write an independent executable that speaks the
[JSON plugin protocol](docs/git-plugin.md#public-plugin-contract) used by
bundled Git. It can return native lists or graphs with explicit follow-up
actions. Use **Plugins → Import Manifest…** to review and register it. The
next milestone is making it possible for someone new to Kajo to build an
instrument in an afternoon.

### See a bundled instrument: Git

**Git Graph** follows the focused local shell, including after you `cd` into
another checkout. It starts at that worktree's HEAD; select a commit and
press **Enter** to open its details. If that shell is not in a worktree,
Kajo offers the repositories you are working in: those of your open
shells first, then saved and recent workspaces and Workshop, with
**Choose Folder…** last. The graph's **Repositories** button switches
repository in place. For staged, unstaged, conflicted, and
untracked paths, click **Plugins** and choose **Git: Review Worktree**.

Stage and unstage operate on one file after confirmation. Kajo does not fetch,
commit, or push from the workbench.

![Kajo’s native Git graph showing four commits and a merge in a demo checkout.](assets/branding/screenshots/linux-git-history.png)

## Agent workflows

Run an agent in a regular shell, or choose **Start Agent** from a worktree
tab to review the checkout and launch Codex or Claude Code through Toimija.
Launching this way requires Toimija and the selected agent on Kajo’s `PATH`.
**Agent Sessions** shows the state Toimija reports; Kajo does not infer
agent state from terminal output.

A tool in a Kajo shell can call `kajo attention 'Review ready'` without
stealing focus. **Next Attention** jumps to the tab when you ask. Ohjaa,
Sykli, and Vessa views are also optional; you can use the shell and its
instruments without any False Systems integration.

## Architecture

![Native Kajo connects a terminal to a local shell and worktree. The CLI sends inspections to the Rust core over a Unix socket; the core provides the native inspector model.](assets/branding/diagrams/local-machine.svg)

The macOS app is Swift with **SwiftTerm**; the Linux app is Rust with
**GTK 4 and VTE GTK 4**. Both use the Rust core for local workspace data
and inspector requests. The CLI uses an [authenticated Unix socket](docs/protocol.md)
to publish to the running app. Plugins run as separate processes.

Kajo has no account, network listener, daemon, or terminal recording.
It owns the local PTYs it opens. Closing the app does not detach those
shells, and restoring a workspace does not restart commands.

## Contributing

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

Kajo is under active development and available under the [MIT licence](LICENSE).
The [founding directive](FOUNDING.md) records the longer design, including
ideas that do not ship today.

**Computing as a craft. A False Systems project.**
