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

## How to compare

Keep the same executable build options, probe and viewport on both
sides. Compare the earlier view (`7bfb0ed` plus the probe) with the new
view, alternating earlier/new/new/earlier for each workload. Only include
complete visible runs. Check scheduled input to first matching draw,
acceptance to draw start, CPU (whole-run user plus system, including the
child) and progress (last minus starting line). The lag target is at
least 30% lower p95 input to draw. Check the regular flood for regressions
as well. This does not measure scanout.

In a partial earlier-view diagnostic, the sixth input of one attempt
waited 7.832 ms between acceptance and draw start; painting took 0.306 ms.
Another attempt saw 8.186 ms from read to worker return on input 2.
Changing the view cannot remove a delay before the worker hands over a
frame. These attempts lost window focus and are not comparison runs.
A paired comparison is pending; there is no measured speedup yet.
