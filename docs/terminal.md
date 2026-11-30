# Terminal integration decision

Kajo embeds SwiftTerm on macOS and VTE GTK 4 on Linux. Both terminal hosts own the PTY, terminal state, and rendering. Kajo supplies the explicit shell or agent command and starting directory; workspace loading and Git inspection are separate from terminal I/O. SwiftTerm is pinned in `Package.swift` and `Package.resolved` and builds with the macOS Command Line Tools. The notes below describe the original companion and the separate, optional GhosttyKit experiment.

## Terminal comparison and regression checks

On macOS, run `make compare-terminal` to compare Kajo and an installed Ghostty
(override the executable with `GHOSTTY=/absolute/path/to/ghostty`). It alternates
five fresh launches of each app with isolated configuration and runs the same
child on a real PTY. It reports launch-to-child readiness and a fixed-output
write/drain time, with the median, range and observed grid. The child gives
the window up to a second to reach the requested grid before writing. The corpus includes
alternate-screen switches, true color, combining text, CJK and emoji, followed
by a sustained text stream. A drain marker is **not** proof of rendered pixels
or a measure of key-to-paint latency. Kajo's own `--typing-probe` measures
PTY echo to a rendered frame separately.

`make test-terminal` checks keyboard-driven splitting, resizing and focus on
real PTYs. On Linux use `xvfb-run -a make test-terminal`; this covers X11, not
Wayland. The Linux test also verifies real Unicode clipboard bytes and
bracketed-paste framing. Its Git and JSON checks prove that publication preserves the operator's
focus, and that explicitly closing a result returns to the pane that produced it.
Set `KAJO_TMUX_PROBE=1` for the Linux test to exercise attachment and detachment
against an isolated tmux server (requires `tmux`).
These probes do not substitute for visual Unicode, IME, macOS clipboard,
accessibility, or remote SSH checks.

Keep the terminal in the installed Ghostty app for the first executable slice. Use Swift and the system AppKit/SwiftUI frameworks for the Kajo UI; keep inspection and protocol logic free of UI imports. This avoids a second language, dependency tree, fork, renderer, or background service in a slice that does not need them.

## Machine evidence

- Apple Silicon, macOS 27.0.1, Swift 6.4 from Command Line Tools, Zig 0.17.1, Rust, zsh and tmux available. Atuin was not on `PATH`. No full Xcode was found; `xcodebuild` requires it. Shell startup files were not changed.
- Installed Ghostty 1.4.0 reports Zig 0.17.0, Metal, Core Text and kqueue. `nm` shows `ghostty_app_new`, `ghostty_surface_new` and `ghostty_surface_read_selection` **in a Mach-O executable** (`otool -hv` reports `EXECUTE`). The installed bundle contains no linkable Ghostty framework. Exported executable symbols aren't an embedding contract.
- The local upstream source matches the v1.4.0 annotated tag `ce787fc18a7782e81585beb63f0d905ccaf69284`, commit `83fb95624b0439ee660c2679b43b38c8b63769cd`. The source is MIT-licensed. Its Zig version guard accepts installed 0.17.1. `GhosttyKit.xcframework` packages the full internal app bindings, distinct from the VT-only archive.
- Ghostty documents launching on macOS via `open -na Ghostty.app`. Its installed config exposes `working-directory`, `initial-window`, and `quit-after-last-window-closed`. Kajo passes those as separate launch arguments through `NSWorkspace`. The installed Ghostty scripting dictionary exposes terminal identity and working directory but not selection read. No Accessibility scraping, automatic clipboard reading, or modification of the installed app is needed. Clipboard reads happen only on **Paste & Inspect**.

## Paths considered

| Approach | Decision |
| --- | --- |
| Native host using Ghostty's full surface | First choice for the alpha. A standalone probe type-checks against the pinned headers; linkage and runtime still need the full library. |
| Thin upstream macOS fork | Fallback if embedding is impractical. Requires pinned source, verified dependencies and a reproducible app build. The installed binary is not a forkable build artifact. |
| VT library with new presentation | Deferred. VT parsing alone does not deliver Ghostty's Metal presentation, native input, PTY and shell behavior. |
| Native companion to the installed app | Implemented. Keeps the real engine and normal shell but does not establish terminal ownership, selection capture or attachment in Kajo. |

## Prove one native surface

From the Kajo checkout, with the pinned Ghostty source at `.build/ghostty-src`:

```sh
make ghostty-probe-typecheck
```

This command passed with the exact v1.4.0 headers. The standalone probe creates a native window and hands its view to GhosttyKit. It requires actual zsh output on a PTY, reads a fixed marker back through Ghostty's terminal buffer, then requires the terminal grid to widen when the window resizes. It does not yet test drawing fidelity, interactive input, clipboard, selection, or the operator's shell setup.

To link and run it, use a machine with full Xcode, its Metal Toolchain, the compatible Zig toolchain, and access to upstream's hash-pinned dependencies. From a normal desktop terminal, run from the Kajo checkout:

```sh
(cd .build/ghostty-src && zig build -Demit-macos-app=false -Demit-xcframework=true -Dxcframework-target=native -Doptimize=ReleaseFast --summary failures)
make ghostty-probe
```

The Zig build targets only the library and its resources, leaving the installed app alone. `GHOSTTY_SLICE` can point to the matching macOS slice from a trusted build of the pinned source, and `GHOSTTY_RESOURCES` to that build's `share/ghostty` directory. Don't substitute `ghostty-vt.xcframework` for `GhosttyKit.xcframework`.

The attempted Zig build here stopped at `UnknownHostName` for `deps.files.ghostty.org`, before producing an archive. Separately, the selected Command Line Tools installation cannot run `xcodebuild` or find `metal` or `metallib`, all explicitly invoked by the pinned build. No archive was linked and the probe has not run. Once it passes, exercise normal input, shell setup, clipboard and selection before swapping the companion for embedded terminals. The broader prior-art comparison, performance comparison and independent review remain open.

Primary references for the next run: [Ghostty source](https://github.com/ghostty-org/ghostty/tree/v1.4.0), [libghostty](https://ghostty.org/docs/libghostty), [Ghostty configuration](https://ghostty.org/docs/config/reference), and [Acme and plumbing](../FOUNDING.md#intellectual-foundations).
