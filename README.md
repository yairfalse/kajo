# Kajo

Kajo opens into a local shell on macOS and Linux, with optional worktree, inspection, and agent controls. It uses SwiftTerm on macOS and VTE GTK 4 on Linux. Neither build requires an installed Ghostty.

The terminal uses Ghostty’s stock dark and ANSI colors. It uses JetBrains Mono when installed and falls back to the platform’s monospace font. Tabs only appear when you open a second terminal.

Shells and terminal apps can set a live tab title. Use **⌘+/−/0** on Mac or **Ctrl++/−/0** on Linux to zoom or reset text in the active terminal.

Find literal text in the active tab’s scrollback with **⌘F** on Mac or **Ctrl+Shift+F** on Linux. Use **Enter** for the next match, **Shift+Enter** for the previous match, and **Esc** to return to the terminal. Search uses the in-memory scrollback only and clears when you switch tabs.

## Install

Use the package built for your operating system and CPU architecture. The packages include a standalone `kajo` CLI. Neither platform needs a compiler to run them. Git is required to register worktrees and inspect commits; path and JSON inspection do not require it.

- **macOS 14 or later:** Extract the macOS archive, move `Kajo.app` to `~/Applications` (create the folder if needed), and put `kajo` in a directory on your `PATH`, such as `~/.local/bin`. The app is ad hoc signed, not notarized.
- **Linux:** Requires a graphical session, GTK 4, and VTE GTK 4 0.76 or later (`vte291-gtk4` on Fedora, `libvte-2.91-gtk4-0` on Ubuntu 24.04). Extract the archive into `~/.local`. Add `~/.local/bin` to your desktop session's `PATH` for the application menu entry, or directly launch `~/.local/bin/kajo-desktop`.

## Build from source

Use the pinned Rust toolchain from `rust-toolchain.toml`. On macOS, install Command Line Tools providing Swift 6.2 or newer. The first Mac build fetches the dependencies pinned in `Package.resolved`. On Linux, install GTK 4 and VTE GTK 4 development files and `pkg-config` (`gtk4-devel` and `vte291-gtk4-devel` on Fedora; `libgtk-4-dev` and `libvte-2.91-gtk4-dev` on Ubuntu 24.04).

```sh
make build      # .build/Kajo.app (macOS) or .build/kajo-desktop (Linux), plus .build/kajo
make run
make package    # archive in .build/ for the current OS and architecture
make install    # user-local installation from this checkout
```

`make cli` builds only the CLI without GTK or Swift. Build and package on the operating system you are targeting.

## Use the terminal and workshop

1. Kajo opens a live shell in your home directory. It uses your `SHELL`, otherwise zsh (or `/bin/sh` on Linux if zsh is unavailable). Press **⌘K** on Mac or **Ctrl+Shift+K** on Linux to search commands. Choose **Open Worktree Shell** to pick a worktree directly, or **Workshop** to register one.
2. Choose a worktree and press **⌘T** on Mac or **Ctrl+Shift+T** on Linux to start a shell there. On Mac the tab strip appears when there are multiple terminals. Use **⌘1–8** for a numbered tab, **⌘9** for the last, and **⌘W** to close the active tab. Cycle with **⌘⇧[/]** on Mac or **Ctrl+Shift+Page Up/Down** on Linux. Local shells are owned by the app; closing a running tab or quitting asks for confirmation and does not detach the shell.
3. In a worktree tab, run `git log --oneline`, select the hash, and choose **Inspect Here** (**⌘⇧I** / **Ctrl+Shift+I**). Confirm the displayed worktree to inspect the commit. **Review Changes** (**⌘⇧R** / **Ctrl+Shift+R**) shows the active tab's staged and unstaged changes.
4. **Start Agent** (**⌘⇧A** / **Ctrl+Shift+A**) previews the worktree and branch. Choose Codex or Claude Code and enter the task. Kajo launches optional `toimija` from its `PATH`; the chosen agent must also be installed. On Mac, if Finder's environment cannot find Toimija, run `.build/Kajo.app/Contents/MacOS/kajo` from a shell that can. Toimija adds its own repository session packet at launch.
5. An agent hook can run `kajo attention 'Review ready'` if it inherited the tab's token. This marks the tab without moving focus. **Next Attention** (**⌘⇧N** / **Ctrl+Shift+N**) jumps to and acknowledges the oldest request. Kajo does not infer attention from terminal output, record prompts or terminal I/O, or resume an ended agent.

Use **⌘P** on Mac or **Ctrl+Shift+P** on Linux for a read-only UTF-8 file preview (up to 128 KiB). To resolve a terminal reference, select text such as `src/store.rs:84` in a worktree tab and choose **Open File Reference**. Kajo asks before opening it and refuses paths outside that worktree.

**Agent Sessions** (**⌘⇧S** / **Ctrl+Shift+S**) asks Toimija who is working across open and registered worktrees. It shows the agent, declared intent and scope, branch, worktree, and reported status. Use **Jump to Tab** for a verified session launched by Kajo, or **Refresh** to check for changes. Sessions started elsewhere are visible but cannot be attached from Kajo. Unregistered worktrees without an open tab are not scanned.

The palette also includes **Ohjaa · Briefing**, **Vessa · Token Usage**, and **Sykli · Proof Status**. The views run the installed local tools on request. Ohjaa and Sykli take a worktree; Vessa shows local recorded usage by UTC day, not a per-worktree total. Missing executables and reported errors are shown explicitly. Kajo does not install any of these tools, apply knowledge, start verification, or collect transcript text with these views.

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
make test-terminal     # Mac: signed application, live zsh and PTY resize
xvfb-run -a make test-terminal  # Linux: requires xdotool, zsh, Vim, and Xvfb
```

The desktop tests publish valid JSON and a real Git commit from a separate CLI and verify that malformed JSON fails. The Linux terminal test sends real X11 keyboard events to Kajo, checks zsh, Vim, PTY resize and worktree context, and checks launch arguments with a stand-in for Toimija without starting an actual agent. These are functional checks, not performance measurements or a Fedora Wayland validation.

See the [local protocol](docs/protocol.md) and [terminal experiment](docs/terminal.md). The optional GhosttyKit probe is not part of the default build or the installed app. Kajo source is MIT licensed.
