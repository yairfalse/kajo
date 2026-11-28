# Terminal integration decision

Keep the terminal in the installed Ghostty app for the first executable slice. Use Swift and the system AppKit/SwiftUI frameworks for the Kajo UI; keep inspection and protocol logic free of UI imports. This avoids a second language, dependency tree, fork, renderer, or background service in a slice that does not need them.

## Machine evidence

- Apple Silicon, macOS 27.0.1, Swift 6.4 from Command Line Tools, Zig 0.17.1, Rust, zsh and tmux available. Atuin was not on `PATH`. No full Xcode was found; `xcodebuild` requires it. Shell startup files were not changed.
- Installed Ghostty 1.4.0 reports Zig 0.17.0, Metal, Core Text and kqueue. `nm` shows `ghostty_app_new`, `ghostty_surface_new` and `ghostty_surface_read_selection` **in a Mach-O executable** (`otool -hv` reports `EXECUTE`). The installed bundle contains no linkable Ghostty framework. Exported executable symbols aren't an embedding contract. Upstream GitHub metadata identified the v1.4.0 tag object as `ce787fc18a7782e81585beb63f0d905ccaf69284`; checkout and source build were not verified.
- Ghostty documents launching on macOS via `open -na Ghostty.app`. Its installed config exposes `working-directory`, `initial-window`, and `quit-after-last-window-closed`. Kajo passes those as separate launch arguments through `NSWorkspace`. The installed Ghostty scripting dictionary exposes terminal identity and working directory but not selection read. No Accessibility scraping, automatic clipboard reading, or modification of the installed app is needed. Clipboard reads happen only on **Paste & Inspect**.

## Paths considered

| Approach | Decision |
| --- | --- |
| Native host using Ghostty's full surface | First choice for the alpha. Requires an actual linkable build artifact, matched headers and an embedding experiment. Not obtained here. |
| Thin upstream macOS fork | Fallback if embedding is impractical. Requires pinned source, verified dependencies and a reproducible app build. The installed binary is not a forkable build artifact. |
| VT library with new presentation | Deferred. VT parsing alone does not deliver Ghostty's Metal presentation, native input, PTY and shell behavior. |
| Native companion to the installed app | Implemented. Keeps the real engine and normal shell but does not establish terminal ownership, selection capture or attachment in Kajo. |

Next experiment: in an environment with upstream source access, obtain the exact v1.4.0 source and its license/build metadata. Use the pinned Zig toolchain to build the full macOS library if available, then prove one native surface with the real zsh, resize, selection and clipboard. Only then choose independent embedding versus a thin fork. Verify performance against the unmodified Ghostty install. The broader prior-art comparison and independent agent review are still outstanding.

Primary references for the next run: [Ghostty source](https://github.com/ghostty-org/ghostty/tree/v1.4.0), [libghostty](https://ghostty.org/docs/libghostty), [Ghostty configuration](https://ghostty.org/docs/config/reference), and [Acme and plumbing](../FOUNDING.md#intellectual-foundations).
