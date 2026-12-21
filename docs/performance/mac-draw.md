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

## When the worker is waiting for its own view

An input can arrive while a frame is already on its way to AppKit. The
worker hands that frame to the view synchronously. Until the view returns,
the worker cannot take another action. Forcing a draw at that point can
delay the very write the user wants to see.

The direct view now checks the bounded action queue under its existing
lock. While any text or paste is still queued, the screen is accepted
and invalidated as usual but neither fast draw is spent on it. Absence
from the queue does **not** prove a write completed or a program echoed it.

A second race appears near the worker's 8 ms projection deadline.
With 250 µs or less left, the worker can write, read older output and
immediately project it. The next read can still precede the response.
In a diagnostic run, a write with 180 µs left produced frames at 0,
307 and 8,317 µs relative to the write-step scheduling decision. Only
the third draw contained the echo. The trace logging was removed before
the comparison.

The near-due frame still goes out immediately. If a read arrives within
4 ms of that decision, one subsequent projection can use the existing
50 µs batch interval instead of waiting 8 ms. This accounts for time in
the synchronous handoff and does not start a timer. The worker's window
starts later than the view's 4 ms window, which starts at text submission.
Neither changes hosted pacing or the default app.

### Same-pane comparison against `c078ee9`

Use the [draw command](#first-split-the-interval) and the same Mac, grid,
compiler settings and metrics as above. Eight completed runs per build,
40 inputs per run, in base/window/window/base blocks. **Window** includes
both changes. The [raw traces](mac-handoff.raw) include all 640 inputs
in that series. Before this series 17 attempts lost visibility or key
status and one timed out waiting for scrolling to start. No incomplete
runs contributed samples. Diagnostic and tuning builds are separate.

| Metric | Base | Window |
|---|---:|---:|
| Scheduled input to draw, p50 | 1.559 ms | 1.559 ms |
| Scheduled input to draw, p95 | 5.207 ms | 3.904 ms |
| Scheduled input to draw, p99 | 16.066 ms | 7.551 ms |
| Worst observed | 18.160 ms | 16.182 ms |
| Submission to child read, p95 | 1.242 ms | 0.179 ms |
| Main queue wait, p95 | 1.550 ms | 1.694 ms |
| Inputs taking multiple draws | 96/320 | 33/320 |
| Whole-run CPU, median | 2.825 s | 2.770 s |
| Line advance, median | 5.586 M | 5.599 M |

This met the target set before tuning: at least 15% lower p95 or 25%
lower p99, with no more than 5% regression in p50, p95, CPU or progress.
The number of inputs taking three draws stayed at seven per build.
In run 14, input 31 still spent 8.096 ms from child read to worker
return and 5.190 ms from view acceptance to drawing. The PTY has no
echo acknowledgement. This is a reduction in measured delays on one
workload, not a bound on response time.
