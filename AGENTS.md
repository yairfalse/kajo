# Repository Guidelines

## Project Structure

Kajo is an open, pluggable terminal designed for agentic workflows. Start with
`README.md` and read [`DESIGN.md`](DESIGN.md) before changing the interface,
editorial assets, or documentation. Consult `docs/protocol.md`,
`docs/terminal.md`, `docs/git-plugin.md` and `docs/instruments.md` before
changing those contracts.

- `rust/` contains the shared core, CLI, Git plugin, and GTK 4/VTE desktop.
- `Sources/` contains the macOS app and SwiftTerm integration. `include/`
  declares the C bridge to Rust; update both sides when changing it.
- `Tests/` holds Rust integration tests and the macOS Swift harness.
  `packaging/` holds the Linux desktop entry; `Experiments/` is not shipped.
- `examples/` holds example instruments, built as Cargo examples and run by
  the plugin host tests. `contract/` holds the fixtures and JSON Schemas.

## Build and Run

Use the pinned Rust toolchain. macOS needs Swift 6.2 or newer; Linux needs GTK 4
and VTE GTK 4 (0.76+) development files and `pkg-config`. Build on the target OS;
use `limactl shell linux-dev` for Linux work from a Mac.

- `make cli` builds the standalone CLI without Swift or GTK.
- `make build` builds the app and CLI under `.build/`; `make run` launches the app.
- `make package` creates the current platform's archive under `.build/`.

## Style and Testing

Use four-space indentation. Use snake_case for Rust modules and functions;
use UpperCamelCase for types and lowerCamelCase for Swift functions. Check Rust
with `cargo fmt --check` and
`cargo clippy --workspace --all-targets -- -D warnings`.

Run `make test` for the Rust core, Git plugin, plugin host and contract tests.
On macOS it also runs the Swift bridge harness, which compiles
`Sources/Instrument.swift` and `Sources/Transport.swift`, and type-checks every
file in `Sources/`. Use descriptive Rust test names that state the behavior being checked;
add regressions beside related cases in `rust/tests.rs` or `Tests/`. For UI or
terminal changes, run `make test-desktop` in a graphical session and
`make test-terminal` on macOS, or `xvfb-run -a make test-terminal` on Linux.
An Xvfb pass covers X11, not Wayland.

## Commits and Pull Requests

Use focused commits with imperative subjects, e.g.,
`feat: draw native Git history lanes` or
`perf(mac): prefer the Metal terminal renderer`. When a remote is configured,
open a draft PR from your branch and push after each commit. Describe the
behavior change, link related issues, and list the checks and platforms verified.
Include screenshots for visible changes when useful. The default branch is
`feature/kajo-linux-macos` (there is no `main`): open pull requests against it,
and update a branch under review by merging `origin/feature/kajo-linux-macos`;
do not rebase or force-push.
