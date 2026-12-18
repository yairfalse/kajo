# When does the Mac echo actually get painted?

The previous [same-pane test](mac-flood-echo.md) measured acceptance
through draw as one interval. That number is **not** Core Text cost. The
first changed screen after a key may still precede its echo. Then the
matching screen can wait for AppKit's next drawing pass.

[Ghostty's Metal renderer](../../research/execution-independence/studies/ghostty-metal.md)
cannot directly draw this pane's screen through the pinned API. Before
changing renderers, we tested scheduling with the same painter.

## First split the interval

Run `make mac-pane`, then, on an uncovered active desktop:

```sh
/usr/bin/time -p .build/kajo-mac-pane --native-load=draw
```

This runs the same 40 scheduled inputs as `--native-load=same`, adding
four columns derived from the first matching draw's existing timestamps.
No extra clocks or printing in the paint callback.

- **accept-to-draw**: entry on the main queue to the start of NSView.draw,
  including Kajo's own view updates and invalidation. Not purely OS time.
- **fill**: acquiring the drawing context, filling and preparing the screen.
- **paint**: the painter call, including row cache work and Core Text.
- **overlays**: selection, composition and draw bookkeeping through the
  timestamp. This is not GPU completion, scanout or physical key latency.

On M4 Pro, macOS 27.2.1, 2× and 110×34 cells, the first six successful
baseline runs gave 240 samples (the three profile runs and the first three
comparison baselines in the [raw logs](mac-draw.raw)). In the 12 longest
acceptance-through-draw intervals, **81.5%** of their summed time came
before draw began. All 12 took multiple draws. Across all 240 inputs,
accept-to-draw p95 was 4.601 ms, paint p95 1.161 ms. For the 169 echoes
in the first draw, those values were 0.072 and 1.087 ms. Stage percentiles
are not additive.

## Same painter, different scheduling

The trial keeps the first immediate draw. Only a direct pane may also
flush the next changed screen immediately within 4 ms of submitting text.
After that AppKit coalesces normally. This adds no timer, and does not
change PTY reads, parser, hosted scheduling or the shipping app.

Before the comparison we required a 20% p95 improvement with no more
than 5% extra CPU or 5% less output progress. Both binaries were optimized
Makefile builds with the same instrumentation. Base is `fe98c4c` plus
the timing probe. Trial adds only the GhostPane change. The comparison
runs are in execution order in the raw logs, alternating which build
went first per pair. Each build has 160 valid samples.

| Metric | Base | Trial |
|---|---:|---:|
| Scheduled input to draw, p50 | 1.667 ms | 1.661 ms |
| Scheduled input to draw, p95 | 9.277 ms | 4.875 ms |
| Worst observed | 24.135 ms | 16.400 ms |
| Acceptance through draw, p95 | 5.716 ms | 1.178 ms |
| Acceptance to start of drawing, p95 | 4.637 ms | 0.077 ms |
| Painter call, p95 | 1.153 ms | 1.106 ms |
| Whole-run CPU, median | 2.955 s | 2.940 s |
| Line advance, median | 5.620 M | 5.560 M |

Nearest-rank percentiles pool individual samples per build. CPU is
`time -p` user + system including the generator. Line advance is the
last observed line minus the starting counter. Interrupted sessions are
not zeroes: six profile attempts lost the active visible window; four
comparison attempts did too and three timed out on the first echo.
Only complete runs are included. No claim about dense Unicode redraws,
energy, actual display presentation, or Metal's potential on other loads.
