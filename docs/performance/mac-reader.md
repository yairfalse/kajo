# Drawing a late response within one flood interval

[Regular run 7, input 32](mac-main.md#measurements) took 4.022 ms
from submission to child read, then waited 3.875 ms from view
acceptance to drawing. The old trace could not separate a delayed
write from a busy reader. The following test reproduces **one**
possible ordering; it cannot tell which occurred in that sample.

Use the same [optimized build and window](mac-draw.md#first-split-the-interval).
Run one at a time:

```sh
/usr/bin/time -p .build/kajo-mac-pane --native-load=lag
/usr/bin/time -p .build/kajo-mac-pane --native-load=draw
```

The lag probe uses the regular 40 scheduled inputs at 97 ms intervals.
Its foreground child polls the actual PTY while writing numbered lines.
When input becomes readable, the child timestamps that observation,
writes one more line and sleeps for 4 ms **before** reading the byte.
The sleep can run long. The child sends both timestamps in the echo
header. The last two columns, in µs, split the existing child interval
at that observation, not at the exact kernel write. The wider header
requires at least 84 columns. The regular probe does not add a sleep.

An older frame can take the first immediate draw. The direct Mac view
now allows its single follow-up until 8 ms after submission, one normal
flood interval instead of half. Neither draw renews the window. No new
timer or PTY delay. The worker's separate 4 ms opportunity after a
near-due write is unchanged. The view cannot identify an echo: unrelated
output in the extra 4 ms can take the follow-up instead. Hosted panes
and the default SwiftTerm app are unchanged.

## Measurements

M4 Pro, macOS 27.2.1, 2×, one visible 110×34 pane. Both optimized
Makefile builds used the same workload. Earlier: `7bfb0ed` plus probe.
New: `3b55c8c`. Each block ran earlier/new/new/earlier. We extended
both series after regular p95 rose from 1.213 to 1.380 ms in the first
block. The [960 raw inputs](mac-reader.raw) are grouped by workload:
one lag block ran first, then three regular blocks, then two more lag
blocks. All 24 comparison runs completed. Four earlier diagnostic attempts
lost key-window status and are not included.

Nearest-rank percentiles pool 240 inputs per column. Times in ms, from
scheduled input to first matching draw, not scanout. CPU is median
whole-run user plus system seconds including the generator. Progress is
median line advance, not a count of individually drawn lines.

| Metric | Lag earlier | Lag new | Regular earlier | Regular new |
|---|---:|---:|---:|---:|
| Dispatch to main actor p95 | 0.022 | 0.173 | 0.068 | 0.179 |
| Acceptance to draw start p95 | 7.586 | 0.030 | 0.033 | 0.028 |
| Echo p50 | 9.915 | 5.750 | 0.898 | 0.917 |
| Echo p95 | 13.550 | 6.016 | 1.213 | 1.320 |
| Echo max | 14.237 | 6.305 | 1.986 | 8.040 |
| CPU (s) | 1.865 | 1.870 | 1.850 | 1.855 |
| Progress (lines) | 5,499,880 | 5,466,088 | 5,835,008 | 5,839,552 |

The lag p95 fell 56%, above the 30% target. The child's observed wait
from readability to read was similar (5.034 vs 5.033 ms at p95).
Ten earlier samples took over 6 ms from read to worker return, versus
none on the new build. This does not establish a fix for worker delays:
only the view's scheduling policy changed.

**Regular p95 rose 0.107 ms (9%).** In the slowest regular sample
(run 11, input 36), 7.146 ms elapsed between timer wake and submitting
input. All regular echoes finished within 2 ms of submission on both
builds, too early to use the extra window. Subtracting wake and dispatch
from each total gives a post-submission p95 of 1.107 vs 1.130 ms
(within 2 µs from truncation). Stage percentiles are not additive.
CPU and line progress changed by less than 1% in both workloads.
These runs support the change for slow readers, not a general latency win.
