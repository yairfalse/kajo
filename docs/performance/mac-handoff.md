# Let the terminal drain while AppKit is busy

In a 3.5 s selection of an Apple silicon System Trace at `02fbbe5`,
the direct worker's p99 runnable interval was 6.92 µs. Its p99 block
in synchronous main-queue dispatch was 1.045 ms. During the longest
such block (3.704 ms), the main thread spent 2.111 ms in a single
Core Animation synchronization wait. That suggested testing the handoff,
not changing thread priority. This one trace did not reproduce the
[earlier slow keys](mac-late.md).

## Bound the backlog

The worker still applies every validated patch to the preceding decoded
screen. For ordinary direct output, one queued callback takes the latest
complete screen. While the view draws it, the worker can fill one more
slot. Replacing a screen with dirty rows invalidates the whole view;
a pair of metadata-only updates must not invent text changes. A screen
older than queued text cannot use the key's fast draw. Neither the lock
nor the pointer to Rust's borrowed response crosses into drawing.

Title, geometry and history events, errors and exit still use the serial
main queue synchronously, after any earlier callback. These can still
block. A transition in mouse or alternate mode cannot overwrite a
pending screen in the other mode. Hosted delivery is unchanged. Closing
a pane drops pending output.

## Reproduce

From the extracted optimized Ghostty Mac archive, run one foreground
window at a time with the same grid:

```sh
Kajo.app/Contents/MacOS/kajo --native-load=handoff
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=draw
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=late
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=backlog
```

The handoff test waits for a shell marker and settled geometry, then
releases a 200,000-line sequence and deliberately holds the main thread
until five worker handoffs complete or one second elapses. With synchronous
delivery, zero completed. With the slot, at least four pending screens
were replaced, and the final rows appeared after release. This is a
progress test, not a measure of normal input latency.

## Same-pane comparison

[Raw runs](mac-slot.raw) in run order, 110×34, 40 inputs each.
Checked is `f85df91`; prior uses the same source and probes, forcing
the local `direct` condition in PaneWorker.start to false in a separate
build. The subsequent pointer-only echo guard is covered by a
deterministic regression, not this comparison. All 12 comparison
runs completed. Earlier development runs are separate.

Across six runs per build, the worker spent 369.619 ms on 3,425
synchronous handoffs versus 7.179 ms on 3,424 candidate handoffs.
That is 107.9 → 2.1 µs on average; longest 3.581 → 0.040 ms. Eleven
pending screens were replaced. The counter measures elapsed time from
decode to worker return during the typing interval. It includes the draw
when synchronous, but **not** later UI work when asynchronous. This is
worker availability, not CPU savings or time to display.

Nearest-rank scheduled input to first matching draw, pooled over 80
keys per build per workload, in ms. CPU is median whole-run user plus
system seconds including the generator. Progress is median line advance
in millions. A draw is not display scanout.

| Workload | p50 prior → checked | p95 prior → checked | Max prior → checked | CPU (s) | Progress (M) |
|---|---:|---:|---:|---:|---:|
| Draw | 0.892 → 0.966 | 1.301 → 1.385 | 1.561 → 4.174 | 1.745 → 1.780 | 5.094 → 5.121 |
| Late | 6.157 → 6.191 | 6.376 → 6.435 | 6.621 → 6.744 | 1.815 → 1.830 | 5.016 → 5.096 |
| Backlog | 2.674 → 2.745 | 2.960 → 2.880 | 3.211 → 3.323 | 1.795 → 1.805 | 4.991 → 5.026 |

Regular p95 rose 84 µs and CPU rose 2%. The gain is continuing to
process terminal output during display stalls. These runs do not
establish a general typing speedup or a bound on tail latency.
