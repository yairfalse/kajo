# When two frames arrive before a key is read

A regular [same-pane flood](mac-draw.md) on the Mac desktop at
`8fc247a` took 12.470 ms from the scheduled input to the first draw
containing its echo. The child had read the key after only 0.565 ms.
Another 8.106 ms passed before the worker returned that frame, and
3.329 ms between acceptance and drawing. The trace counted three draws;
it cannot identify the contents of individual PTY reads.

## Reproduce the ordering

Use the optimized Ghostty build on Apple silicon. Run one active window
at a time; the probes use disposable shells. From the extracted archive:

```sh
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=backlog
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=draw
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=deadline
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=lag
```

The backlog child polls its PTY. When input becomes readable, it keeps
writing numbered lines for at least 1 ms before reading the key. It sends
both timestamps in its echo. This deliberately differs from the
[slow reader](mac-reader.md), which sleeps after one more line. Readability
is observed by the program, not timestamped at the kernel write. Every
sample requires visible, focused output, a matching echo and advancing
line numbers. The target is a shorter worker wait after the read, not
a faster child.

## Bound the extra work

When output was already pending as a direct write completed, two early
frames can both contain unrelated output. The second normally reinstates
the 8 ms flood interval. If it arrives before 2 ms from the post-write
decision, the worker instead gives the next pending output that earlier
deadline, once. A quiet PTY gets no new wakeup. The second frame tells
the view it can keep one extra immediate draw inside its **original**
8 ms window. Neither the hint nor a draw extends the window. Closely
queued writes can flush a pending frame but keep the first check's
deadline. An old idle frame deadline alone does not qualify. No change
to hosted panes, SwiftTerm or the host protocol.

A stream has no echo acknowledgement. The extra projection and draw can
also carry unrelated output. They cost work during sustained output and
are not a latency guarantee. A child that reads late, a busy main thread
or a delayed compositor can still make a key feel slow.

## Mac arm64 comparison

M4 Pro, macOS 27.2.1, 110×34. Prior is `8fc247a` with the backlog
probe added, checked is `381346f`. Both used the same
optimized packaging and probe workload. The [raw traces](mac-backlog.raw)
are in run order. Each workload used prior/checked/checked/prior; all
except lag also ran in reverse order. One prior deadline run missed
its anchor frame in slot 26 and is excluded in full. Earlier exploratory
runs are separate. These are local results, not CI thresholds.
Inputs here are spaced by 97 ms. The subsequent fix for overlapping
writes is covered by deterministic tests for streaks of 2–16 writes
and for writes after reserving a draw, not by these measurements.

Times in ms from scheduled input to first matching draw, **not** screen
scanout. Nearest-rank percentiles pool complete runs of 40 inputs. CPU
is median whole-run user plus system seconds including the generator.
Progress is median line advance in millions, not individually drawn lines.

| Workload | Inputs | p50 | p95 | p99 | Max | CPU (s) | Progress (M) |
|---|---:|---:|---:|---:|---:|---:|---:|
| draw prior | 160 | 1.010 | 1.665 | 4.050 | 24.627 | 1.925 | 5.346 |
| draw checked | 160 | 0.977 | 1.344 | 1.578 | 1.582 | 1.970 | 5.533 |
| backlog prior | 160 | 13.742 | 17.512 | 17.841 | 18.021 | 2.050 | 5.613 |
| backlog checked | 160 | 2.740 | 3.058 | 3.352 | 3.362 | 2.020 | 5.642 |
| deadline prior | 120 | 0.977 | 1.738 | 3.663 | 3.772 | 2.070 | 5.997 |
| deadline checked | 160 | 0.990 | 1.632 | 2.065 | 2.496 | 2.050 | 5.802 |
| lag prior | 80 | 5.837 | 6.207 | 7.430 | 7.430 | 2.050 | 5.434 |
| lag checked | 80 | 5.813 | 6.062 | 6.526 | 6.526 | 1.910 | 5.516 |

Backlog p95 fell 83%. The child's observed readability-to-read p95 was
similar (1.446 vs 1.417 ms). Child read to worker return fell from
8.118 to 1.061 ms at p95, and acceptance to draw start from 7.435 to
0.035 ms. All 160 prior backlog inputs spent more than 6 ms from child
read to worker return, versus none of 160 checked. Stage percentiles
are not additive.

Regular CPU rose 2.3%; deadline progress fell 3.2%. The worst regular
prior input spent 14.081 ms before the child read the key and another
9.699 ms before the worker returned. The original stall did not recur
consistently outside the backlog probe; the data do not establish an
upper bound on regular typing latency.
