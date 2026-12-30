# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Read `AGENTS.md` (contributor rules), `DESIGN.md` (visual and writing rules) and
`FOUNDING.md` (the design directive) before changing the interface or the
protocols. `docs/protocol.md`, `docs/git-plugin.md` and `docs/instruments.md`
are the contracts; `contract/*.json` (fixtures and JSON Schemas) is their
executable form. `docs/terminal.md` records why SwiftTerm and VTE are the
terminal engines.

## Commands

Build on the target OS. Rust uses the pinned toolchain in `rust-toolchain.toml`.
Linux needs `gtk4-devel` and `vte291-gtk4-devel` (Fedora) or `libgtk-4-dev`
and `libvte-2.91-gtk4-dev` (Ubuntu); macOS needs Swift 6.2+.

```sh
make cli            # the standalone kajo CLI only; needs neither GTK nor Swift
make build          # app + CLI under .build/ (GTK app on Linux, Kajo.app on macOS)
make run
make test           # core lib, Git plugin, plugin host and contract tests; macOS also runs the Swift
                    # bridge harness (2 app files) and type-checks every file in Sources/
make test-desktop   # GTK/AppKit integration tests; needs a graphical session
make test-terminal  # PTY probes; Linux: xvfb-run -a -s "-screen 0 1280x1024x24" make test-terminal (X11 only, not Wayland)
cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings   # required clean
```

Single tests:

```sh
cargo test --locked --lib deck::                 # one core module's tests
cargo test --locked --lib bridge_drives          # one test by name fragment
cargo test --locked --test contract              # the protocol fixtures
cargo test --locked --test git_plugin <name>
cargo test --locked --release --features linux-desktop --test desktop   # GTK integration
```

Core tests that need a data directory set `KAJO_DATA_DIR` through the
`DataDir` guard in `rust/tests.rs`; integration tests pass it to child
processes. Never run two in-process tests that set it without the guard.

## Architecture

Kajo is a terminal workbench with **one Rust core and two native shells**:
the macOS app (Swift + SwiftTerm, `Sources/`) and the Linux app (Rust +
GTK 4/VTE, `rust/desktop.rs` and the GTK-only modules it declares with
`mod`). The goal is to make both desktops thin renderers and test their
shared decisions in the core.

On macOS, `Workshop.swift` is the app model, `KajoView.swift` the window,
`KajoApp.swift` the delegate and launch, and `main.swift` only starts it.
`Probe.swift` lists the `kajo --*-probe` self-tests and the other
`*Probe.swift` files implement them (`TerminalProbe.swift` has
`--terminal-probe`, `--typing-probe` and `--launch-probe`); none of them ships
behaviour the app itself uses.

On Linux, `desktop.rs` only starts the app. `workshop.rs` opens the window:
`Workshop` holds the handles every action needs, each action is one of
its methods. `command_table()`, `Navigator::COMMANDS` and `GIT_GRAPH`
together map every registry ID to one; a test keeps their union equal to
`BUILTINS`. `workshop_panel.rs` is the side panel,
`workspace_state.rs` its saved projects and worktrees, `events.rs` the
publication thread and main-loop events, `actions.rs` the
keys and palette, `plugin_host.rs` plugin commands and Git Graph,
`agents.rs` Toimija, `hints.rs` the hint line and `ui.rs` shared helpers.

### The core (`rust/`, the `kajo` lib)

- **`core.rs`** — `Request`/`inspect`: the publication kinds (`json`,
  `commit`, `path`, `attention`), the JSON inspector tree, Git inspection
  with deadlines. `Error` is a plain message string shown to users.
- **`transport.rs`** — the authenticated Unix socket (peer UID, 0600, instance
  lock, 1 MiB frames, 8 workers, bounded backlog). The CLI publishes through
  it; both desktops serve it.
- **`deck.rs`** — the tab/pane model: pane limit, one split per tab, focus
  on close/cycle, titles and their cleaning, workspace focus order, saved
  layouts, the attention queue. The model exposes pane IDs and
  `Deck::view()` for desktop integration.
- **`side.rs`** — what is open beside the terminals (Workshop, a plugin view,
  Return or a result), the published result that waits behind it, and the
  pane to go back to. Linux opens plugin views and Return in windows of
  their own and reports those too (`hold_results_for` in `workshop.rs`).
- **`commands.rs`** — every built-in command, default chords per platform,
  plugin rows from manifests, palette ranking, and binding resolution
  (`Registry`). The registry writes chords in a canonical form such as
  `primary+shift+n`, where primary is Command on macOS and Control on
  Linux. It reads legacy spellings; when two saved bindings name one chord,
  the first command ID in sorted order gets it. Replacement prompts include
  disabled providers.
- **`plugin.rs`** — the plugin standard (`docs/plugins.md`): manifests, the
  bundled ones in `plugins/` and yours in the data folder's `plugins/`,
  finding programs and tools, invoking a provider process
  (stdin request → stdout reply, limits, cancel tickets), `shortcuts.json`.
- **`context.rs`** (Return records), **`navigation.rs`** (workspaces),
  **`preferences.rs`**/`theme.rs` (settings and the one palette both
  desktops render), **`repositories.rs`**, **`workbench.rs`** (file
  preview, Toimija sessions, the Ohjaa and Vessa reports),
  **`workflow.rs`** (the bundled Workflow plugin: Toimija, Sykli, Ohjaa
  and Vessa), **`attention.rs`** (tokens and signals).
- **`bridge.rs`** — the C ABI for Swift: `kajo_call(json) -> json`, a tagged
  `Call` enum with `deny_unknown_fields` so a renamed Swift key fails
  loudly. Stateful parts live here as process globals: the deck
  (`operation: deck`, every reply carries the tab strip), what is open
  beside it (`operation: side`, drawn by `Workshop.draw`) and the socket
  listener (`operation: transport`: `bind`, `next`, `reply`). The macOS
  listener in `Sources/Transport.swift` delivers requests to
  `Workshop.acceptPublication` in `Sources/Workshop.swift`. The app uses
  the same Rust socket implementation as Linux and the CLI.

Binaries: `kajo` (CLI, `cli.rs`), `kajo-git` (bundled Git plugin,
`git_plugin_main.rs`), `kajo-workflow` (bundled Workflow plugin,
`workflow_plugin_main.rs`), `kajo-desktop` (Linux, feature `linux-desktop`).

### Trust boundaries (do not loosen)

Terminal bytes, plugin output and socket requests are untrusted data.
Selecting text never executes it; the socket has no command or input kind;
plugin replies are rows and lanes, never markup or code; relative paths and
commits need an explicit local directory and a remote path is never mapped
to a local one; attention tokens route a request but grant nothing. The
contract fixtures encode these, so a change that breaks one is a protocol
change and needs the prose updated with it.

### Where duplication still lives

Both desktops use `commands.rs` for palette rows, ranking, default
shortcuts, the palette key (`palette_chord`) and binding assignments.
On Linux every command is a window action named by its registry ID with
the registry's keys (`apply_registry` in `actions.rs`), so GTK's own
accelerators run them all. On macOS `Sources/Commands.swift` maps IDs to
actions and `Sources/MainMenu.swift` only places them in the menu bar.
Both desktops take their tab and pane decisions from `deck.rs`: they own
the widgets and PTYs, tell the model what happened and draw its view.
On Linux `rust/terminal.rs` calls it directly; on macOS `TerminalDeck` in
`Sources/MacTerminals.swift` calls it through the bridge (`DeckModel` in
`Sources/Instrument.swift`) and publishes the view each reply carries. Graph
cells are laid out in the core (`graph.rs`); the plugin pane's page stack,
the drawing of cells and ASCII lanes, the Return
view model, workspace restore and picker filtering, and the repository
chooser and agent-session rows also have desktop-specific logic.
Check the native callers before changing a rule in the core, and keep
shared user-facing strings in one place. Record launch, draw and
verification measurements in `docs/engineering-round.md`.

## Conventions worth knowing

- Test names state the behaviour: `closing_the_owner_promotes_the_split_and_keeps_the_tab_name_and_position`.
- Commit subjects are imperative with a scope when platform-specific: `fix(mac): …`, `feat(linux): …`.
- The default branch is `feature/kajo-linux-macos`; there is no `main`. Pull requests target it, and branches under review are updated by merging `origin/feature/kajo-linux-macos`; never rebase or force-push.
- `Experiments/` (the Ghostty embedding probe) is not shipped; see `docs/terminal.md` for why SwiftTerm and VTE are the engines today and what would reopen that decision.
