# Mac main-queue waits during output floods

[Regular run 2, input 37](mac-deadline.md#measurements) spent 5.757 ms
between frame decode and view acceptance. Its timestamps did not cover
the preceding draw. To measure that overlap on new inputs we temporarily
recorded every draw from entry through the painter call, including draws
that did not touch the echo row. We intersected these intervals with
the matching frame's main-queue wait. This measures overlapping time,
not the cause of the rest of the wait.

In four complete runs of 40 inputs per workload on the prior build, 11
regular waits and 17 deadline waits exceeded 500 µs. All 28 involved a
preceding draw. Painting overlapped 11 and 10 respectively. The summed
overlap was 15.730 of 46.566 ms (34%, using integer microseconds). In
the five longest deadline waits every preceding draw rasterized 33 rows
and copied 33 images. Diagnostic instrumentation was removed before
comparing the builds.

## Paint a short burst once

The direct Mac pane already knows the exposed rectangle and the last
painted screen. If more than half the row positions changed **and**
more than half the new lines are absent from that screen, it can paint
the exposed rows together. Checking reuse first keeps ordinary scrolling
on the row cache, even just after a burst.

For short printable ASCII rows it builds one narrow sRGB image and fills
the unused right side with the ground color. Allow room for the font's
rightmost ink and centered glyph origin; clip each row vertically as
before. A wide line, a grapheme span, a non-ASCII scalar, a missing or
fallback glyph, or failure to make the strip uses individual cached rows.
The cursor and view overlays are drawn afterward. The active cache is
cleared on a strip draw and filled again on demand. A sudden return to
scrolling can therefore require a cold paint.

Only the direct Mac experiment opts in. The native probe compares the
result with an independent full paint at 1× and 2× on sRGB and Display P3
canvases, including complex text, the right margin, a fixed header, a scroll and another
exposure. These are bitmap comparisons, not physical display measurements.

## Measurements

M4 Pro, macOS 27.2.1, 2×, one active 110×34 pane. Same optimized builds
and [commands](mac-deadline.md#make-the-timing-race-common) as before.
**Checked** is the previous painter (`bcffe33`, unchanged at `a3ac618`);
**ready** is the new painter (`987b341`). No diagnostic logging.

The [480 raw samples](mac-main.raw) are grouped by workload in run order
within each group. Each block used checked/ready/ready/checked, 40 inputs
per run. We completed one deadline block and two regular blocks rather
than the intended three each. Ten deadline and six regular attempts lost
key-window status and were excluded. All complete comparison runs are
included; earlier diagnostics and tuning were separate.

Times in ms, nearest-rank percentiles across 80 inputs per deadline
column and 160 per regular column. Echo measures scheduled input to
first matching draw, not scanout. CPU is median whole-run user plus
system seconds including the generator. Progress is median line advance,
not a count of individually drawn lines.

| Metric | Deadline checked | Deadline ready | Regular checked | Regular ready |
|---|---:|---:|---:|---:|
| Main wait p95 | 2.267 | 0.011 | 1.593 | 0.012 |
| Paint p95 | 1.042 | 0.384 | 1.031 | 0.416 |
| Echo p50 | 2.323 | 0.842 | 1.527 | 0.928 |
| Echo p95 | 4.120 | 1.358 | 3.407 | 1.328 |
| Echo p99 | 4.286 | 1.822 | 3.844 | 2.144 |
| Echo max | 4.286 | 1.822 | 3.880 | 8.897 |
| CPU (s) | 2.895 | 1.900 | 2.685 | 1.840 |
| Progress (lines) | 5,572,010 | 5,849,464.5 | 6,132,160 | 6,392,384 |

Both workloads cleared the target of 20% lower paint p95 with no
regression above 5% in echo p95, CPU or progress in these runs. Main
waits above 500 µs fell from 21 to none across the two workloads. With
only two deadline runs per build, its p99 is the maximum. These results
do not establish a bound on stalls.

The worst regular echo **increased**. In regular run 7, input 32, the
child took 4.022 ms to read the input and another 3.875 ms elapsed
between view acceptance and drawing. Main wait was 0.004 ms and paint
took 0.368 ms. The timestamps do not explain either long interval.
