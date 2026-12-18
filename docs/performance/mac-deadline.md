# Catching the Mac pane at a frame deadline

[Run 14, input 31](mac-draw.md#when-the-worker-is-waiting-for-its-own-view)
spent 8.096 ms from child read to worker return, then 5.190 ms between
view acceptance and the start of drawing. The trace did not record the
worker's internal deadline. It cannot prove which branch that input took.

## Make the timing race common

Use the same [optimized build and active window](mac-draw.md#first-split-the-interval).
Run one copy at a time:

```sh
/usr/bin/time -p .build/kajo-mac-pane --native-load=deadline
/usr/bin/time -p .build/kajo-mac-pane --native-load=draw
```

Both send 40 keys while the child writes numbered lines in the same pane.
The **regular** probe uses fixed 97 ms intervals. The **deadline** probe
keeps 97 ms slots but wakes 20 ms before each slot ends. It takes a fresh
worker return and targets 7.450 to 7.800 ms after it in 50 µs steps, five
sweeps of eight offsets. The actual projection decision precedes the
return. This aims at the end of the worker's 8 ms interval, not an exact
deadline. Late anchors, late frames and missed submission slots fail the run.
Latency starts at the targeted input time, not the anchor.

In a separate diagnostic build, temporary worker logging recorded the
time remaining at the post-write decision. Across 120 targeted inputs,
25 took three draws. In 24 of those the worker flushed a near-due frame while still
awaiting a response. One crossed the deadline by 9 µs. A byte stream does
not acknowledge which read contains an echo; this identifies a scheduling
opportunity, not the contents of every intervening frame.

## Keep the fast draws for the response

During a direct burst the worker has unpresented output. When it flushes
a frame on a write with at most 250 µs left, it marks that frame for
normal AppKit drawing in the private Mac handoff. This now also covers
crossing the deadline during the write and reads. A lone previous frame
can leave a deadline too: **without pending damage** the first echo
continues to get an immediate draw.

The view applies the marked frame in order and invalidates its area.
It does not synchronously paint it while the worker is blocked in the
handoff. Both fast draws remain available. No extra timer, change to
the hosted protocol or change to the default SwiftTerm app. A response
already present in a marked frame could wait for normal AppKit drawing
if the stream then stops.

## Measurements

M4 Pro, macOS 27.2.1, 2×, one active 110×34 pane. Both optimized
Makefile builds used the same probe without diagnostic logging:
**prior** is `b518686` plus the probe, **checked** is `bcffe33`.
Six complete runs per build per workload, repeating prior/checked/checked/prior.
The [960 raw samples](mac-deadline.raw) are in completion order. One
regular baseline preceded the deadline series; the other regular runs
followed it. The comparison excludes four incomplete deadline baselines
(two lost visibility, one missed slot, one echo timeout) and two regular
candidate attempts that lost visibility. Earlier tuning runs are separate.

Nearest-rank percentiles pool 240 inputs per column. Times are milliseconds
from scheduled input to the first matching draw, not scanout. CPU is the
median of whole-run user plus system seconds including the generator.
Progress is median line advance, not a count of individually drawn lines.

| Metric | Deadline prior | Deadline checked | Regular prior | Regular checked |
|---|---:|---:|---:|---:|
| p50 | 2.502 | 1.639 | 1.495 | 1.469 |
| p95 | 10.033 | 4.027 | 3.566 | 3.254 |
| p99 | 11.583 | 4.986 | 7.599 | 3.684 |
| Worst observed | 11.653 | 5.945 | 8.042 | 7.242 |
| Inputs taking three draws | 33 | 9 | 3 | 0 |
| CPU seconds | 2.760 | 2.750 | 2.705 | 2.705 |
| Line advance | 5.529 M | 5.502 M | 5.578 M | 5.624 M |

The target was at least 25% lower deadline p95 with no more than 5%
regression in regular p50 and p95, CPU or progress. Deadline p95 fell
60%. On that workload, acceptance to the start of drawing fell from
5.314 to 0.047 ms at p95. Main queue wait instead rose from 1.159 to
1.663 ms. On regular run 2, input 37 spent 5.757 of 7.242 ms there.
These results don't rule out a longer stall on another run. In particular
the original 16.182 ms maximum did not recur even in the baseline.
