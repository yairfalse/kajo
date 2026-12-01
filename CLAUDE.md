# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Read `AGENTS.md` (contributor rules), `DESIGN.md` (visual and writing rules) and
`FOUNDING.md` (the design directive) before changing the interface or the
protocols. `docs/protocol.md`, `docs/git-plugin.md` and `docs/terminal.md`
are the contracts; `contract/*.json` is their executable form.

## Commands

Build on the target OS. Rust uses the pinned toolchain in `rust-toolchain.toml`.
Linux needs `gtk4-devel` and `vte291-gtk4-devel` (Fedora) or `libgtk-4-dev`
and `libvte-2.91-gtk4-dev` (Ubuntu); macOS needs Swift 6.2+.

```sh
make cli            # CLI + Git plugin only; needs neither GTK nor Swift
make build          # app + CLI under .build/ (GTK app on Linux, Kajo.app on macOS)
make run
make test           # core lib tests, Git plugin tests, contract fixtures (+ Swift harness on macOS)
make test-desktop   # GTK/AppKit integration tests; needs a graphical session
make test-terminal  # PTY probes; Linux: xvfb-run -a make test-terminal (X11 only, not Wayland)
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
`mod`). Both are meant to be thin renderers; every decision belongs in the
core so it is made once and tested once.

### The core (`rust/`, the `kajo` lib)

- **`core.rs`** — `Request`/`inspect`: the publication kinds (`json`,
  `commit`, `path`, `attention`), the JSON inspector tree, Git inspection
  with deadlines. `Error` is a plain message string shown to users.
- **`transport.rs`** — the authenticated Unix socket (peer UID, 0600, instance
  lock, 1 MiB frames, 8 workers, bounded backlog). The CLI publishes through
  it; both desktops serve it.
- **`deck.rs`** — the tab/pane model: pane limit, one split per tab, focus
  on close/cycle, titles and their cleaning, workspace focus order, saved
  layouts, the attention queue. Pure: no widgets, no PTYs. Desktops map a
  `PaneId` to a widget and redraw from `Deck::view()`.
- **`commands.rs`** — every built-in command, default chords per platform,
  plugin rows from manifests, palette ranking, and binding resolution
  (`Registry`). Chords have one stored form, `primary+shift+n` (primary =
  Command on macOS, Control on Linux); both legacy spellings still parse.
- **`plugin.rs`** — manifests, `plugins.json`, invoking a provider process
  (stdin request → stdout reply, limits, cancel tickets), `shortcuts.json`.
- **`context.rs`** (Return records), **`navigation.rs`** (workspaces),
  **`preferences.rs`**/`theme.rs` (settings and the one palette both
  desktops render), **`repositories.rs`**, **`workbench.rs`** (Toimija /
  Ohjaa / Sykli / Vessa views), **`attention.rs`** (tokens and signals).
- **`bridge.rs`** — the C ABI for Swift: `kajo_call(json) -> json`, a tagged
  `Call` enum with `deny_unknown_fields` so a renamed Swift key fails
  loudly. Stateful parts live here as process globals: the deck
  (`operation: deck`, every reply carries the tab strip) and the socket
  listener (`operation: transport`: `bind`, `next`, `reply`). It compiles
  and is tested on Linux too.

Binaries: `kajo` (CLI, `cli.rs`), `kajo-git` (bundled Git plugin,
`git_plugin_main.rs`), `kajo-desktop` (Linux, feature `linux-desktop`).

### Trust boundaries (do not loosen)

Terminal bytes, plugin output and socket requests are untrusted data.
Selecting text never executes it; the socket has no command or input kind;
plugin replies are rows and lanes, never markup or code; relative paths and
commits need an explicit local directory and a remote path is never mapped
to a local one; attention tokens route a request but grant nothing. The
contract fixtures encode these, so a change that breaks one is a protocol
change and needs the prose updated with it.

### Where duplication still lives

Logic is being moved out of the desktops into the core (see the
`feat/shared-core-contract` commits). Not yet moved: the plugin pane's
page stack and lane geometry, the Return view model, workspace restore
and picker filtering, the repository chooser and agent-session rows, and
the Swift socket listener in `Sources/Transport.swift` (superseded by
`operation: transport`). When touching a feature, check whether the core
already decides it (`deck.rs`, `commands.rs`) before adding a rule to
`Sources/*.swift` or `rust/desktop.rs`; if both desktops still implement
it, move it to the core first. Strings shown to users should come from one
place. `docs/engineering-round.md` is the per-round measurement log
(launch, draw and verification numbers), the place to record such numbers.

## Conventions worth knowing

- Test names state the behaviour: `closing_the_owner_promotes_the_split_and_keeps_the_tab_name_and_position`.
- Commit subjects are imperative with a scope when platform-specific: `fix(mac): …`, `feat(linux): …`.
- Branches under review are updated by merging `origin/main`; never rebase or force-push.
- `Experiments/` (the Ghostty embedding probe) is not shipped; see `docs/terminal.md` for why SwiftTerm and VTE are the engines today and what would reopen that decision.
