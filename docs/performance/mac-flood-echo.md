# Typing inside a flooding Mac pane

The first screen change after a key can be **older than the key**. Drawing
it immediately spent the fast draw on scrolling output. The response could
then wait a full 8 ms projection interval, plus AppKit scheduling.

In the opt-in direct pane, a completed write during a burst now brings
the pending projection forward to gather a response for up to 250 µs.
It never extends an earlier deadline. Clean writes schedule no redraw.
Old damage alone cannot throttle the next read. A fresh read may also
contain older bytes, so one follow-up can use the 50 µs batch interval
before normal pacing resumes. These are scheduling targets: poll rounds
up to milliseconds, and a PTY offers no echo acknowledgement. Later
output can still wait. No change to hosted rendering or the default app.

## Reproduce

Build the [native pane](../terminal.md#opt-in-appkit-pane-100) and leave
its window visible and active:

```sh
/usr/bin/time -p .build/kajo-mac-pane --native-load=same
```

A foreground program on the disposable PTY writes numbered lines in groups
of 128 below a fixed header. It reads a byte between groups and prints
the cumulative input with the child's monotonic read time in the header.
Erasing the previous terminator prevents a partial timestamp from matching.
The probe submits 40 text commits at 97 ms intervals. It captures the first
draw of the matching header, checks focus, visibility, geometry, increasing
line numbers and timestamp order, and rejects missed input slots.

The trace separates timer wake and dispatch, commit to child read, child
read to worker return, decoding, main queue wait, and acceptance through
draw. These measure a synthetic interactive program and AppKit drawing,
not shell line editing, physical keyboard input or scanout.

## Measurements

M4 Pro, macOS 27.2.1, 2×, one 110×34 pane. Both optimized binaries use
the same Swift probe linked to the direct worker at `f9e38bc` (old) or
the updated worker (new). Six runs per build, alternating which ran first.
All 480 input slots completed. Nearest-rank percentiles pool 240 samples
per build; the per-run values below show the spread. These runs verified
visibility and the pane's first-responder status, not whether the window
was key. The probe now also rejects inactive windows.

| Scheduled input to draw | Old | New |
|---|---:|---:|
| p50 | 8.250 ms | 1.600 ms |
| p95 | 15.760 ms | 8.922 ms |
| p99 | 18.665 ms | 9.292 ms |
| Worst observed | 18.822 ms | 9.344 ms |

The child-read-to-worker-return p95 fell from 9.224 to 0.558 ms.
The first draw after submission contained the echo for 173 of 240 keys,
up from zero. The remaining tail includes dispatch and AppKit drawing:
acceptance through draw alone reached 5.677 ms at p95. Stage percentiles
are not additive.

Median line advance fell 2.5% (5.77 → 5.63 million). Median whole-run
CPU including the generator was similar (2.785 → 2.790 s). Line advance
is progress in the stream, not a count of individually drawn lines.
These are the complete final comparison runs. Earlier development runs
lost focus or visibility, changed grid, or timed out; they are excluded.

Columns: run, build, grid, line advance, whole-run CPU seconds (`time -p`
user + system), p95 µs for commit to child read, child read to worker
return and acceptance through draw, then total p50, p95 and max µs,
and number of keys taking more than one draw.

```text
1 old 110x34 5889664 3.01 2998 8131 7093 7805 14221 18015 40
2 new 110x34 5737841 2.8 1098 552 5626 1587 8761 9165 11
3 new 110x34 5979520 2.83 1183 626 5416 1644 8945 9223 11
4 old 110x34 5980672 2.89 1309 8194 7510 7064 10843 18492 40
5 old 110x34 6043264 2.79 1255 8133 7370 7392 12143 18479 40
6 new 110x34 5629553 2.81 1101 538 5725 1600 8793 9292 12
7 new 110x34 5625600 2.78 1096 552 5720 1523 9150 9344 12
8 old 110x34 5618176 2.76 1251 9342 6591 8922 18168 18677 40
9 new 110x34 5586033 2.77 1150 550 5683 1587 8909 9246 12
10 old 110x34 5647217 2.78 1300 8124 7417 10242 16296 18822 40
11 old 110x34 5648256 2.76 1200 8116 7618 7658 12536 15273 40
12 new 110x34 5584369 2.73 1179 538 5604 1615 8809 9207 9
```

## Cross-checks

Two [fixed-output runs](mac-cpu.md) per build (old/new/new/old) used
0.448/0.465/0.442/0.442 Kajo CPU seconds for one million lines. The
corresponding quiet typing p95 values were 1.402/1.387/1.918/1.496 ms.
One fixed run lost the visible grid and was retried. These small checks
do not establish a quiet latency improvement or an energy measurement.
