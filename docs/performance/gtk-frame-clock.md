# Why a ready GTK pane waits for a frame

Keep the experimental [GTK pane](../../Experiments/PersistentTerminal/gtk-pane/src/main.rs)
event-driven. On this display, asking GTK to start work at keypress did
not improve median key-to-pixel latency. Only the unchanged build was
traced, so we cannot tell which frame each variant used. Waiting for the
worker inside the key handler can catch it, but holds up input when the
shell is silent. Neither approach is in the app.

## The gap

Kajo `7b19770`, Fedora 45 x86_64, GTK 4.24.2. In [100 quiet samples](gtk-frame-clock.raw)
the GTK input cycle flushed and resumed events **before** the pane received
the screen notification, every time. There was no intervening pane draw.
For example, sample 0 resumed at 0.575 ms, queued at 2.008 ms and entered
the painter at 23.538 ms after injection.

| Quiet trace, ms | p50 | p95 |
|---|---:|---:|
| IM commit to GTK flush-events | 0.154 | 0.196 |
| IM commit to pane notification | 1.469 | 1.761 |
| Notification to drawing | 19.746 | 23.620 |
| Drawing through GTK after-paint | 3.842 | 5.167 |
| After-paint to observed pixel | 11.932 | 26.056 |
| Injected key to observed pixel | 38.607 | 54.549 |

The first two intervals overlap. Do not sum percentiles. GTK
[requests a flush on input](https://github.com/GNOME/gtk/blob/4.24.2/gdk/gdksurface.c#L2165)
and its [idle clock](https://github.com/GNOME/gtk/blob/4.24.2/gdk/gdkframeclockidle.c#L353)
can defer the next cycle until the next refresh even if the previous
cycle didn't paint. The draw callback takes the latest complete frame,
not a sequence of old frames waiting in a queue.

## Scheduling experiments

Separate release builds without tracing. Nearest-rank p50 / p95 in ms,
100 samples per cell. These are exploratory runs on a shared machine,
in order, not matched pairs. Load varied substantially.

| Change to the direct pane | Quiet | Flood |
|---|---:|---:|
| Unchanged | 37.5 / 41.9 | 38.8 / 50.6 |
| Request UPDATE at text commit | 38.5 / 53.2 | 38.5 / 50.0 |
| One tick at commit | 37.8 / 50.1 | 39.0 / 50.2 |
| Queue a draw at commit | 37.8 / 43.8 | 38.6 / 50.1 |
| Request UPDATE after drawing a new frame | 46.3 / 78.4 | 50.3 / 116.2 |
| One tick after drawing | 39.4 / 54.9 | 39.0 / 51.0 |
| Two ticks after drawing | 35.7 / 42.3 | 38.9 / 51.0 |
| Unchanged | 39.6 / 52.8 | 38.7 / 50.7 |
| Wait for notification at commit (2 ms timeout) | 21.8 / 37.3 | 39.4 / 74.6 |
| Two ticks after drawing, repeat | 54.7 / 103.1 | 39.9 / 57.1 |
| Unchanged, slower keys | 42.7 / 83.4 | 43.6 / 55.5 |
| Two ticks after drawing, slower keys | 41.7 / 53.0 | 43.1 / 49.9 |

The ticks requested no redraw themselves. Slower keys used 70 + (sample
loop index modulo 23) ms after each pixel instead of 8 + (index modulo 9).
The two-tick change was not a repeatable win.

## What a missed frame costs

As a diagnostic only, poll the notification socket for readability for
up to 2 ms after each accepted text commit, without consuming the byte.
The normal GTK callback still queues the draw. Repeat in reverse order:

| Order | Quiet p50 / p95, ms | Flood p50 / p95, ms |
|---|---:|---:|
| Unchanged | 41.7 / 54.5 | 38.8 / 50.1 |
| Wait | 21.0 / 25.0 | 37.8 / 41.8 |
| Wait | 21.2 / 32.2 | 37.6 / 41.7 |
| Unchanged | 41.8 / 53.7 | 38.8 / 50.6 |

That saves roughly a refresh on the quiet workload, but the notification
is not an acknowledgement of a key. Other output can trigger it; a silent
program need not trigger it at all.

In a separate control, send 100 `a` press/release pairs and Return with
XTest in one flush to the same raw PTY job. Instead of painting on input,
read exactly 101 bytes, check the letters and final CR, then write a
completion marker. Time injection through observing that file at 250 µs
poll intervals. Two fresh trials per entry in the order above (four per
build), all correct:

| Build | Burst completion times, ms |
|---|---|
| Unchanged | 7.909, 7.392, 7.235, 6.757 |
| Wait | 222.441, 222.350, 222.054, 221.852 |

Do not spend a wait per key on the GTK thread. Test any future change
against silent input as well as a visible echo.

## Measurement details

Use the [Linux pixel recipe](README.md#linux--ubuntu-24045-arm64-vm-4-vcpu-6-gb-gtk4vte-076)
with the release `kajo-gtk-pane` instead of `kajo-desktop`, the qualified
x86_64 libghostty-vt (digest starts `1f5decc7`), GTK simple IM and
`GSK_RENDERER=cairo`. Cage 0.3.1 used wlroots 0.20.2 with the X11 backend
and Pixman inside private Xvfb. [xframe](../../Experiments/PersistentTerminal/validation/xframe.rs)
clears the grid and writes 18 × 60 cells per key. Flood adds output every
3 ms. Each load has two blocks of four warmups and 50 measured inputs.
The Wayland runs passed `quantiles direct-wayland`. The accessibility
bus was unavailable. These are synthetic compositor pixels, not one-cell
echo, GPU timing or physical display latency.

For the separate trace, use Linux CLOCK_MONOTONIC in the driver and
GLib monotonic time in the pane. Write markers to a separate append-only
file. The raw columns are microseconds relative to injection. Record
`key` inside the IM commit handler, `flush` and `resume` on the GTK frame
clock's events signals, `queue` on reading the notification byte,
`draw` just before the pane paint callback, `after_paint` on the clock
and `pixel` on the driver's first observed change. Keep the two quiet
blocks, dropping the warmups. Do not infer input-to-frame correspondence
from these markers under flood.
