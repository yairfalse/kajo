# Kajo

Kajo is a local desktop workshop for Git worktrees and a read-only inspector for commits, local paths, and JSON. The macOS and Linux apps share the same Rust workspace and inspector core. Terminals run separately; Ghostty is optional.

## Install

Use the package built for your operating system and CPU architecture. The packages include a standalone `kajo` CLI. Neither platform needs a compiler to run them. Git is required to register worktrees and inspect commits; path and JSON inspection do not require it.

- **macOS 14 or later:** Extract the macOS archive, move `Kajo.app` to `~/Applications` (create the folder if needed), and put `kajo` in a directory on your `PATH`, such as `~/.local/bin`. The app is ad hoc signed, not notarized.
- **Linux:** Requires a graphical session and the GTK 4 runtime (on Ubuntu 24.04, `libgtk-4-1`). Extract the archive into `~/.local`. Add `~/.local/bin` to your desktop session's `PATH` for the application menu entry, or directly launch `~/.local/bin/kajo-desktop`.

## Build from source

Use the pinned Rust toolchain from `rust-toolchain.toml`. On macOS, also install the Xcode Command Line Tools with a macOS SDK. On Linux, install GTK 4 development files and `pkg-config` (on Ubuntu 24.04: `libgtk-4-dev` and `pkg-config`).

```sh
make build      # .build/Kajo.app (macOS) or .build/kajo-desktop (Linux), plus .build/kajo
make run
make package    # archive in .build/ for the current OS and architecture
make install    # user-local installation from this checkout
```

`make cli` builds only the CLI without GTK or Swift. Build and package on the operating system you are targeting.

## Use the workshop

1. Add a project, then choose **Register…** and select a Git worktree. Use the project and worktree pickers to choose a context.
2. **Open Terminal** requests a terminal in that worktree. macOS uses Terminal by default. Linux checks for GNOME Terminal, Konsole, Xfce Terminal, Kitty, Alacritty, xterm, or Ghostty. Set `KAJO_TERMINAL` in the app's launch environment to choose a macOS app name or Linux executable (one value, not a shell command). If no terminal is available, the workshop and inspector still work.
3. Enter a commit ID, path, or JSON in the inspector, or publish from a terminal while the desktop app is open:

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
```

On Linux, `xvfb-run -a make test-desktop` can exercise the built GTK app in a virtual display. Desktop tests publish valid JSON and a real Git commit from a separate CLI, and verify that malformed JSON fails. For interactive verification, use the steps above, quit and reopen to confirm the project is restored, and run `pwd` in the launched terminal.

See the [local protocol](docs/protocol.md) and [terminal experiment](docs/terminal.md). The optional GhosttyKit probe is not part of the default build or the installed app. Kajo source is MIT licensed.
