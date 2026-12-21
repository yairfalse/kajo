# Can Ghostty draw an existing Kajo pane?

**Keep AppKit, the stock VT library and one screen owner. Do not fork
Ghostty for Metal on this evidence.** The current renderer cannot be
plugged into Kajo's validated frames through either C interface at the
[qualified revision](https://github.com/ghostty-org/ghostty/tree/2f1c682bc2443198540ddf5eca5e863b65489fb5).
This is a finding about this pin, not a prediction about future APIs.
The [Mac timing experiment](../../../docs/performance/mac-draw.md) improved
same-pane p95 without changing the engine or the painter.

## What the pin actually accepts

- [Public VT render state](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/include/ghostty/vt/render.h#L22) is a snapshot
  **for a caller to draw**. On the qualified macOS archive (SHA-256
  `b676f94d2dbb88e998fe75f15306346d380d0e7297f0fe97970c5edafae2a592`),
  `nm -arch arm64 -gU` found `ghostty_terminal_new` and
  `ghostty_render_state_update`, not `ghostty_surface_new` or
  `ghostty_surface_draw`.
- [The app header](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/include/ghostty.h#L1) calls itself internal. Kajo's
  [older surface experiment](../../../Experiments/GhosttySurface/main.swift#L49)
  supplied a command, not a frame. [Surface initialization](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/Surface.zig#L687)
  chooses [the exec PTY backend](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/termio/backend.zig#L13), and
  [Termio creates a terminal](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/termio/Termio.zig#L273). Replacing a
  direct session with that surface hands execution ownership to Ghostty.
  Adding it beside Kajo's engine duplicates state. Neither draws a hosted
  replica. Sending escape sequences to reconstruct a screen would require
  another parser.
- [The renderer](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/renderer/State.zig#L13) borrows a locked live
  terminal. [Frame update](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/renderer/generic.zig#L1424) handles
  synchronized output, viewport scrolling, images and dirty state.
  [GPU cell construction](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/renderer/generic.zig#L2630) consumes its
  internal render state. [Metal](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/renderer/Metal.zig#L78) takes an
  AppKit NSView and installs a layer for IOSurface contents. Calling draw alone
  does not [update the frame](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/renderer/Thread.zig#L460).

## One owner for changed rows

[Updating render state consumes terminal damage](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/include/ghostty/vt/render.h#L644).
The [implementation](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/terminal/render.zig#L1200) explicitly assumes
one consumer. A mutex serializes access but cannot restore consumed flags.

This was checked with two independent render states on **one** 10×5
terminal in the pinned macOS archive. The probe enumerated zero-based
dirty rows after each update with `ghostty_render_state_row_iterator_next_dirty`
and cleaned that state. Both got rows 0–4 at initialization and none on a
second idle update. Each edit below was one VT write, moving the cursor to
row 3, column 3, replacing one cell and returning home:

| Bytes | Update order | A dirty rows | B dirty rows |
|---|---|---|---|
| `ESC[3;3HX ESC[H` | A then B | 0, 2 | none |
| `ESC[3;3HY ESC[H` | B then A | none | 0, 2 |
| `ESC[3;3HZ ESC[H` | A then B | 0, 2 | none |

Spaces separate operations and were not written. This demonstrates missed
damage notifications, not a claim that two independent terminals interfere.

## Boundary for a future renderer

1. **Direct**: Kajo's [engine](../../../Experiments/PersistentTerminal/src/engine.rs#L332)
   updates a single Ghostty render state. The [worker](../../../Experiments/PersistentTerminal/src/pane.rs)
   builds a viewport and exports changed rows. A second reader of the same
   terminal is unsafe for incremental drawing even on a single thread.
2. **Hosted**: that worker has a validated replica, not the host's terminal.
   The host alone interprets output and generates terminal replies. View
   destruction must detach without killing the shell. Do not send PTY bytes
   back through another emulator or change the control lease for a painter.
3. **Common**: both paths already meet at [ScreenFrame](../../../Experiments/PersistentTerminal/client-app/Screen.swift#L161).
   Apply every delta in order to the last accepted frame, even when skipping
   presentation. A GPU consumer could take the latest complete immutable
   screen. Compare against the last painted screen or union skipped damage;
   rebuild on resize, scale change or lost GPU resources. Keep selection,
   marked text, focus, accessibility and native instruments in Kajo.
4. **Only if paint dominates another measured workload**: compare a Kajo
   Metal painter behind this boundary with Core Text. For an upstream
   renderer-only experiment, the required change is a frame input **before**
   glyph shaping and atlas allocation, detached from surface I/O. It needs
   font metrics, cell spans, styles, cursor and overlay semantics. An
   external PTY callback alone would still require an emulator on the
   hosted client. Requalify Unicode, colors, damage, IME, accessibility,
   resize, detach/reattach, CPU, memory and actual presentation before
   any cutover. Retain the current painter as the rollback path.
