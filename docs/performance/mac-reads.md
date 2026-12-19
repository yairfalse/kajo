# Skip the empty read after a timed Mac batch

The [direct Mac worker](mac-batch.md) used to drain up to 32 blocks
on every turn. In the baseline trace 39,189 of 40,813 reads returning
EAGAIN followed exactly one successful PTY read since the previous
EAGAIN or the start of the window. Of 42,497 successful reads, 40,496
returned 1,024 bytes. These observations are not PTY capacity guarantees.

Only a **timeout** of the existing 50 µs streaming wait now uses the
single-block nonblocking pump. A short read is not EOF. Further data
remains on the master until the next turn, which can add a batch wait
when a second block was ready. The pump checks child status before
the read rather than at the end of the drain. Input, close, interrupted
waits, pending replies, echo checks and ordinary polling keep the full
drain. A full drain also follows an empty turn's return to normal polling.

## System calls

One separate Instruments System Trace per build, `--native-load=late`,
40 inputs each. Use the [same three-second worker window](mac-batch.md#worker-scheduling).
In the syscall export count reads starting within that window on the
pane thread requesting 8,192 bytes (the PTY, not the one-byte wake
pipe). Sum successful return sizes; Darwin errno 35 is EAGAIN.

| Build | Bytes | Successful reads | EAGAIN | Total PTY reads |
|---|---:|---:|---:|---:|
| Prior | 42,198,204 | 42,497 | 40,813 | 83,310 |
| Checked | 41,866,250 | 41,524 | 3,871 | 45,395 |

90.5% fewer empty reads and 45.5% fewer PTY reads overall, with 0.8%
fewer bytes. These are counts, not time saved.

## Unprofiled runs

[Run log](mac-reads.raw) in attempt order. Repeat the [packaged Mac
workloads](mac-batch.md#packaged-desktop) at 110×34 on Apple silicon.
Prior is `a8ff830`. Checked adds the timed single read. Diagnostic is
the same Rust change with extra Swift reporting on failure only.

Four completed fixed runs per build. Median process CPU through the
millionth line's draw fell from 233.3 to 223.7 ms (system CPU 101.4
to 90.0 ms). Wall time was 915.1 to 920.6 ms. Whole-run CPU including
the generator was unchanged at 1.325 s. Medians are calculated separately.

Two complete runs per build per typing workload. Nearest-rank scheduled
input to first matching draw in ms, pooled over 80 keys. CPU is median
whole-run user + system seconds. Progress is median line advance in millions.

| Workload | p50 prior → checked | p95 | Max | CPU (s) | Progress (M) |
|---|---:|---:|---:|---:|---:|
| Draw | 0.904 → 0.914 | 1.277 → 1.223 | 2.833 → 3.148 | 1.950 → 1.780 | 6.29 → 6.24 |
| Late | 6.218 → 6.226 | 6.544 → 6.493 | 6.914 → 6.771 | 1.940 → 2.035 | 6.25 → 6.14 |

Only 16 of 39 attempts completed. Ten prior and nine checked attempts
failed visibility checks. One prior attempt failed the combined echo
or progress check. Three checked late-reader attempts timed out. On the
last timeout the window was no longer visible or key; no draws, counter
advance or expected prefix were observed. The earlier two lack this
diagnostic. The causes are unresolved. All completed runs are included;
they do not rule out a responsiveness regression. Recheck under continuous
foreground ownership before release.

## Distinguishing a hidden pane from a slow echo

The same-pane probe originally checked visibility before input but could
then spend eight seconds waiting for a draw of the header. In a separate
reproduction, hiding the pane and ordering its window out immediately
after submission caused that timeout. The worker completed 1,015 handoffs,
the counter advanced and the echo reached the pane, but there were zero
draws. Ordering out the window alone could instead produce a draw that
failed the combined echo/progress check. Neither observation establishes
the cause of the earlier timeouts.

The probe now checks the window, pane, focus and grid while waiting for
the echo and at the first matching draw. An observed interruption still
fails the run; it does not restart the clock, replay a key or count as
latency. An uninterrupted missing echo still has the eight-second limit.

Run this regression from the extracted archive in the foreground:

```sh
Kajo.app/Contents/MacOS/kajo --native-load=interrupt
```

It hides its own pane after sending one key to the late reader. It must
reject the interrupted sample, see the echo, observe a later screen with
a higher line counter while still hidden, then draw the echo after
restoring the window. It reports no latency samples. Use
`--native-load=late` separately for all 40 keys.
