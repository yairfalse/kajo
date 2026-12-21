# Where the Mac pane spent a keystroke

The direct pane was drawing **before there was any new text**. AppKit's
`insertText` ended composition on every key. Even with nothing marked, that
invalidated the entire pane. While the main thread drew the previous screen,
the worker had already decoded the echo and was waiting to deliver it.
Skipping the empty unmark leaves real composition alone. Drawing the affected
cached rows directly into AppKit also avoids snapshotting a second full bitmap.
An exposed rectangle must restore even unchanged rows, including the former
cursor position. Other clients still use the retained-canvas path.

## Same pane, same endpoint

Apple M4 Pro, macOS 27.2.1, visible 2× window, optimized build, direct
`zsh -dfi`. Each run committed 20 single x characters through `insertText`
240 ms apart. Times end when the AppKit draw of the echoed text returns,
not at scanout. [Raw output](mac-pane-echo.raw), A/B then B/A. A is the
pane at `935eb14` with timing added; B has both fixes. The extra rows
below isolate the first change. These are development measurements, not
cutover thresholds.

| Run | Echo median / p95 (ms) | Median main queue wait (µs) | Two draws / 20 | 50k lines through draw (ms) |
|---|---:|---:|---:|---:|
| A | 4.953 / 6.616 | 3761 | 18 | 95.54 |
| B | 1.226 / 1.509 | 24 | 0 | 101.19 |
| B | 1.257 / 1.675 | 27 | 0 | 90.08 |
| A | 3.699 / 6.352 | 2821 | 14 | 98.42 |
| Empty unmark fix only | 1.756 / 2.222 | 26 | 0 | 92.41 |
| Empty unmark fix only | 1.770 / 2.326 | 26 | 0 | 89.44 |

Median is sorted observation 11, p95 observation 19. The scroll result
changed direction; there is no consistent scroll win. No change to the
PTY, Rust runtime, Ghostty parser, or worker scheduling was needed.

## Reading the probe

Run `make test-mac-pane` with the [desktop prerequisites](../terminal.md#opt-in-appkit-pane-100).
`native-us` includes the sample number, draw count, dirty size in points,
seven consecutive intervals in microseconds, then total microseconds:

1. Text commit through the worker's return from Rust, including the shell,
   VT processing and encoding. This is not parser time alone.
2. Swift decoding and screen validation.
3. Waiting to run on the main thread.
4. Accepting the frame through entry to draw.
5. Background fill and setup.
6. Painting the grid (including the bitmap snapshot on A).
7. Final composition through draw completion.

The comparison used the existing draw callback timestamp; the final probe
keeps the first draw per frame so a later exposure cannot overwrite it.
Intervals are truncated independently. Summary times use nanoseconds.

SwiftTerm uses the same prompt and text commit, but `reference-us` reports
**cumulative** times to the first parsed batch and the following renderer
callback. The probe checks the expected buffer after the callback, not the
contents of a GPU frame. Its 2.702 ms p95 on this run is context, not a
head-to-head display measurement. This does not cover physical key events,
busy panes, hosted latency, interactive input methods or screen readers.
