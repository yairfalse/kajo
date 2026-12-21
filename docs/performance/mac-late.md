# A busy reader can miss the 2 ms check

In a 160-input [backlog](mac-backlog.md) recheck at `b92ec7f`, two
inputs spent over 6 ms between the child read and the matching worker
return. The child kept the key unread for 1.968 and 4.568 ms after
observing readability. Main-thread dispatch had already taken 4.129
and 6.381 ms respectively. The new probe reproduces the **unread
intervals**, not the earlier dispatch stalls.

## Reproduce on a packaged Ghostty Mac desktop

Run in the foreground, one window at a time, from an extracted archive:

```sh
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=late
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=backlog
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=draw
```

The late child continues writing numbered lines for **at least** 1.968 ms
on odd samples and 4.568 ms on even samples after polling readable. As
in backlog, the parent checks both timestamps, a complete echo, advancing
line numbers, focus and visibility. Normal draw uses no added delay.

## What changes

After writing during an existing flood, the direct worker keeps its
2 ms check. If the same partial set of rows has kept changing since
before the write, it can bring forward one more pending frame to 5.5 ms
from the same decision. This leaves roughly 1 ms after the longer
observed wait and 2.5 ms before 8 ms, not a promise of either margin:
AppKit starts its 8 ms draw window at submission, before the worker
finishes writing. Neither reservation renews it. Quiet panes get no
new timer.

A cut before or after a newline can include or omit the cursor row.
Count that row consistently when comparing activity; never change
actual paint damage. A cursor moving between rows repaints both. The
final guard requires a stable cursor row as well as a stable partial
region, excluding cursor-only and whole-screen activity. A change
cancels the extra chance even if it wasn't an
echo. An echo inside the same region can cost an unnecessary frame.
There is no PTY acknowledgement, text matching or special row number
in the scheduler.

## Mac arm64 results

M4 Pro, 110×34. Prior: `b92ec7f` plus the probe. Checked: `423dfe6`
with the late check. [Complete runs in order](mac-late.raw),
40 inputs per run at 97 ms intervals. One prior late run stopped at
sample 9 (invalid echo or stalled flood); one checked late run timed
out waiting for initial scrolling. Both were excluded in full and
replaced. Exploratory and instrumented runs are separate.

These widely spaced inputs do not exercise overlapping writes. A later
regression test covers a second write 2.1 or 4.5 ms after the first:
intervening frames must not postpone the original 5.5 ms deadline.
The worker retains that deadline until due or activity changes, and
keeps the second write's 2 ms check even if it falls after that frame.

Times in ms from scheduled input through first matching draw, not
scanout. Nearest-rank percentiles pool complete inputs. Worker >6 counts
child-read to worker-return waits over 6 ms. CPU is median whole-run
user + system seconds including the generator. Progress is median line
advance in millions.

| Workload | Keys | p50 | p95 | Max | Worker >6 | CPU (s) | Progress (M) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Late prior | 160 | 14.660 | 19.071 | 31.926 | 67 | 2.155 | 3.810 |
| Late checked | 160 | 6.331 | 16.426 | 27.912 | 10 | 2.065 | 4.892 |
| Backlog prior | 80 | 2.866 | 13.180 | 28.334 | 6 | 2.175 | 4.589 |
| Backlog checked | 80 | 2.807 | 6.988 | 32.182 | 4 | 2.145 | 5.241 |
| Draw prior | 80 | 1.010 | 1.718 | 8.271 | 0 | 2.035 | 5.792 |
| Draw checked | 80 | 1.042 | 1.565 | 3.651 | 0 | 2.090 | 5.868 |

For the short and long late cases separately, worker waits over 6 ms
fell from 54 to 4 and 13 to 6 out of 80 each. Five of the ten remaining
inputs took over 5.5 ms from submission to child read. Seven came from
the last checked run. The two builds saw different load: observed
readability-to-read p95 was 5.470 vs 4.878 ms and progress varied
substantially. These are local results, not an isolated CPU speedup.

Regular CPU rose 2.7%. The worst backlog input got slower: 17.924 ms
to child read, then 11.627 ms to worker return. The extra check cannot
guarantee a bound under contention or eliminate dispatch stalls.
