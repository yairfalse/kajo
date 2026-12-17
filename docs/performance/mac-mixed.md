# Mac typing with a busy split and JSON inspector

The split producing output was making thousands of synchronous main-queue
handoffs for hundreds of draws. The change limits **unsolicited screen
updates** on the direct Mac worker to one per 8 ms during a burst. It still
feeds every byte to Ghostty. Input, resize and exit bypass the delay, and
the last change has its own poll deadline even if output stops. No periodic
redraw when idle. Hosted sessions and the shipping SwiftTerm app are unchanged.

## Results

M4 Pro, macOS 27.2.1, 2× visible window, optimized builds, 54 × 16 typing
grid, disposable zsh shells. Original = `fb1306f` with the same probe;
paced = that build with only the direct Mac worker changed. Round 1 ran
paced then original. Round 2 reversed both build and workload order.
[Raw samples](mac-mixed.raw) are in execution order.

**p95 milliseconds from scheduled input to AppKit draw** (38th of 40):

| Other work | Original 1 | Paced 1 | Original 2 | Paced 2 |
|---|---:|---:|---:|---:|
| Quiet | 1.878 | 1.901 | 2.079 | 2.105 |
| Output flood | 6.809 | 1.867 | 7.502 | 2.305 |
| Inspector updates | 2.388 | 2.613 | 2.687 | 2.024 |
| Both | 12.317 | 5.349 | 11.178 | 4.792 |

Quiet p95 rose by about 0.025 ms in both pairs. Inspector-only results
varied in direction. In the combined test, time **after** text commit
alone was 6.646 → 2.734 and 9.066 → 2.994 ms at p95. That interval
excludes waiting to start the input handler; the table includes it.

| Combined workload, ~3.88 s | Original 1 | Paced 1 | Original 2 | Paced 2 |
|---|---:|---:|---:|---:|
| Numbered lines advanced | 574,436 | 2,807,285 | 503,871 | 2,876,354 |
| Change in last drawn frame ID | 8,437 | 486 | 7,201 | 485 |
| Flood pane draws | 708 | 486 | 736 | 485 |
| Inspector updates observed | 108 | 113 | 107 | 113 |

**CPU tradeoff:** In round 2, `/usr/bin/time -p` reported 4.52 → 10.26
CPU seconds (user + system) for the combined run, including launch, the
output generator and teardown. Wall time was 4.97 → 4.98 s. The paced
run did more work per CPU second but used more total CPU under an unlimited
flood. Quiet CPU was 0.45 → 0.43 s. No energy or fixed-work claim.

## Reproduce

Follow the [Mac pane setup](../terminal.md#opt-in-appkit-pane-100). Keep
the window uncovered. Run these separately, using the same display:

```sh
.build/kajo-mac-pane --native-load=quiet
.build/kajo-mac-pane --native-load=flood
.build/kajo-mac-pane --native-load=inspect
.build/kajo-mac-pane --native-load=both
```

All cases keep the same split and JSON view. A strict timer off the main
thread schedules one character every 97 ms. The probe verifies the exact
echo and records wake lateness, dispatch to input, worker, decode, main
queue wait, and draw path in µs. The next two columns measure from text
commit and from deadline respectively. Values are independently truncated.
These are synthetic events, not physical keys or scanout.

The flood runs `seq -f '%.0f' 1 50000000`. The last complete numbered
line in the model and the last drawn frame must both advance per sample.
Line count is not a count of individually displayed rows. The inspector
alternates 768 and 769 records through Kajo's background JSON inspection
path. It checks for a new SwiftUI result ID per sample, not a fully expanded
tree or a GPU presentation. The last two columns count draws and observed
tree replacements since warmup.

Incomplete development runs are excluded: default `seq` rounded values
above 999999, one sample failed a combined validity check and another
timed out waiting for echo. The final probe uses decimal counters, checks
visibility and reports separate failure reasons. No inference about
SSH, hardware input, SwiftTerm parity or a default switch. The flood is in
a different pane. If the typing pane itself floods, unrelated output could
use the first immediate frame after input and its echo could wait for the
next frame. These measurements do not bound that delay.
