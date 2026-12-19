# One wait during sustained Mac output

On the direct Mac worker a readable PTY often woke poll only to start
a [50 µs sleep](mac-cpu.md). After four consecutive output turns within
one pending frame, wait up to the same **requested** 50 µs on just the
input pipe, then drain the nonblocking master. Input or closing the
pipe interrupts that wait. Swift still owns the wake byte. A PTY hangup
during this interval is seen at the drain, not by poll. The scheduler
can run the worker later than requested.

An empty turn, completed write or projection resets the streak. Keep
the normal path for a short burst, a pending write or terminal reply,
an [echo check](mac-late.md), a near frame deadline or a wake descriptor
outside fd_set. The worker checks for shell exit once at the end of
each bounded drain (up to 32 blocks), even on an empty turn. It still
processes replies per block. The hosted path and public single-block
pump keep their previous behavior.

## Packaged desktop

[Run log](mac-batch.raw), Apple silicon, extracted optimized Ghostty
archives: prior `13cb211` and checked with this worker. Run one
foreground window at a time at 110×34, with developer library paths
unset. From each extraction:

```sh
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=fixed
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=draw
/usr/bin/time -p Kajo.app/Contents/MacOS/kajo --native-load=late
```

Four fixed runs each, medians: one million lines through final draw
955 → 949 ms, Kajo process CPU 245 → 241 ms, whole-run CPU including
the generator 1.36 → 1.36 s. No clear fixed-work CPU win. A separate
150 µs tuning trial took 1.53 s versus 0.94 s; longer waits limited
writer progress.

Same-pane flood, two complete runs per build per workload. Nearest-rank
scheduled input to matching draw in ms, pooled over 80 keys. CPU is
median whole-run user + system seconds; progress is median line advance
in millions. A draw is not display scanout.

| Workload | p50 prior → checked | p95 | Max | CPU (s) | Progress (M) |
|---|---:|---:|---:|---:|---:|
| Draw | 0.933 → 0.919 | 1.257 → 1.123 | 1.758 → 1.358 | 1.930 → 1.820 | 5.94 → 6.30 |
| Late | 6.240 → 6.195 | 6.555 → 6.358 | 6.845 → 6.667 | 2.035 → 1.925 | 5.88 → 6.48 |

Ten other typing runs lost visibility (six prior, four checked); one
prior run failed the combined echo/progress check at input 8 for an
unknown reason. The log gives the failure for each incomplete attempt.
All complete runs are included. Retries left the order unbalanced;
these small samples do not establish a general latency improvement.

## Worker scheduling

Separate Instruments System Trace launches of `--native-load=late`,
in recording order. In the thread-state export, take the three seconds
ending 300 ms before the pane worker's last state ends. Identify the
worker by pane-step stacks; match blocked intervals to context-switch
samples by thread and start time. Counts are intervals, not syscall
totals. The last three columns partition blocked intervals; other
includes unmatched or empty stacks.

| Build | Running ms | Runnable ms | Blocked | poll | batch sleep / select | Other |
|---|---:|---:|---:|---:|---:|---:|
| Prior | 587.8 | 299.5 | 47327 | 18913 | 27753 / 0 | 661 |
| Checked | 476.4 | 37.0 | 40303 | 635 | 2756 / 36814 | 98 |
| Prior repeat | 582.7 | 44.5 | 42892 | 5237 | 36745 / 0 | 910 |

The first run had much more runnable time. Against the closer repeat,
the worker blocked 6% fewer times despite **more** batch waits. Median
select block was 62.67 µs versus 62.88 µs for the repeat's sleeps.
These are profiled windows of a variable-rate workload, not equal
amounts of output or a measure of battery use.
