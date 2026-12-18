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
