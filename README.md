# Kajo

Kajo is a Linux desktop terminal with a worktree workshop and a read-only inspector for Git commits, paths, and JSON. The macOS build shares the Rust workspace and inspector core but still opens a separate terminal until its embedded surface is ready. Neither build requires an installed Ghostty.

## Install

Use the package built for your operating system and CPU architecture. The packages include a standalone `kajo` CLI. Neither platform needs a compiler to run them. Git is required to register worktrees and inspect commits; path and JSON inspection do not require it.

- **macOS 14 or later:** Extract the macOS archive, move `Kajo.app` to `~/Applications` (create the folder if needed), and put `kajo` in a directory on your `PATH`, such as `~/.local/bin`. The app is ad hoc signed, not notarized.
- **Linux:** Requires a graphical session, GTK 4, and VTE GTK 4 0.76 or later (`vte291-gtk4` on Fedora, `libvte-2.91-gtk4-0` on Ubuntu 24.04). Extract the archive into `~/.local`. Add `~/.local/bin` to your desktop session's `PATH` for the application menu entry, or directly launch `~/.local/bin/kajo-desktop`.

## Build from source

Use the pinned Rust toolchain from `rust-toolchain.toml`. On macOS, install the Xcode Command Line Tools with a macOS SDK. On Linux, install GTK 4 and VTE GTK 4 development files and `pkg-config` (`gtk4-devel` and `vte291-gtk4-devel` on Fedora; `libgtk-4-dev` and `libvte-2.91-gtk4-dev` on Ubuntu 24.04).

```sh
make build      # .build/Kajo.app (macOS) or .build/kajo-desktop (Linux), plus .build/kajo
make run
make package    # archive in .build/ for the current OS and architecture
make install    # user-local installation from this checkout
```

`make cli` builds only the CLI without GTK or Swift. Build and package on the operating system you are targeting.

## Use the terminal and workshop

1. On Linux, Kajo opens a live shell immediately. It uses an absolute `SHELL` if set, otherwise zsh if available or `/bin/sh`. **Workshop** opens the workspace controls. Add a project and **Register…** a Git worktree.
2. Choose a worktree and press **Ctrl+Shift+T** to start a shell there. Use **Ctrl+Shift+Page Up/Down** to switch tabs and **Ctrl+Shift+C/V** to deliberately copy or paste. Local shells are owned by the app; closing a running tab or quitting asks for confirmation and does not detach the shell.
3. In a registered worktree terminal, run `git log --oneline`, select the hash, and press **Ctrl+Shift+I**. Confirm the displayed local worktree to inspect the commit. **Ctrl+Shift+R** reviews the active worktree's staged and unstaged changes. On macOS, **Open Terminal** still launches Terminal.app by default, or the macOS app named by `KAJO_TERMINAL`.
4. On Linux, **Ctrl+Shift+A** opens **Start Agent**. Review the worktree and branch, pick Codex or Claude Code, and enter the task. Kajo launches the optional `toimija` executable from your `PATH` in a dedicated terminal tab; the chosen agent must also be installed. Toimija adds its own repository session packet at launch.
5. A tool or hook in a Kajo-launched agent tab can run `kajo attention 'Review ready'` when it has inherited that tab's token. The request marks its tab without moving focus. **Ctrl+Shift+N** jumps to and acknowledges the oldest pending request. Kajo neither scrapes terminal output to infer attention nor records prompts or terminal I/O, and it does not claim to resume an ended agent.

Enter a commit ID, path, or JSON in the inspector, or publish from a terminal while the desktop app is open:

   ```sh
   printf '%s\n' '{"revisions":[1,2],"verified":true}' | kajo view json
   kajo inspect commit "$(git rev-parse --short HEAD)" "$PWD"
   kajo inspect path README.md "$PWD"
   ```

The app must be open to receive CLI publications. Each successful request replaces the current inspector. Invalid requests leave it alone. The path inspector shows metadata, not contents. `kajo --help` lists the client commands.

Workspace metadata is restored from `~/Library/Application Support/Kajo/workspace.json` on macOS and `${XDG_DATA_HOME:-$HOME/.local/share}/kajo/workspace.json` on Linux. Paths are local to the machine. Kajo has no account, network listener, daemon, terminal recording, or automatic routing.

## Verify

```sh
make test
make test-desktop      # run in a graphical session
xvfb-run -a make test-terminal  # Linux: requires xdotool, zsh, Vim, and Xvfb
```

The desktop tests publish valid JSON and a real Git commit from a separate CLI and verify that malformed JSON fails. The Linux terminal test sends real X11 keyboard events to Kajo, checks zsh, Vim, PTY resize and worktree context, and checks launch arguments with a stand-in for Toimija without starting an actual agent. These are functional checks, not performance measurements or a Fedora Wayland validation.

See the [local protocol](docs/protocol.md) and [terminal experiment](docs/terminal.md). The optional GhosttyKit probe is not part of the default build or the installed app. Kajo source is MIT licensed.
