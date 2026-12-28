# Kajo before an engine change

Partial baseline for [#90](https://github.com/yairfalse/kajo/issues/90), Kajo
`ff553ad`, release builds, Rust 1.97.1. No engine replaced. The files here
are probe output, not performance promises. Keep the two runs separate.
Paired numbers below are nearest-rank p50 / p95 unless labelled otherwise.

## Mac — M4 Pro, macOS 27.2.1, SwiftTerm

Time from process start to the first completed frame after parsed shell
output. An in-flight frame can finish before the text is visible; allow
one more frame. [First process after build](mac-first.raw): 890.7 ms
(one observation, not a controlled cold-cache distribution).

| Warm output frame, ms (20 per side per round) | Round 1 | Round 2 |
|---|---:|---:|
| [Same app](mac-baseline.raw), A | 138.3 / 142.1 | 139.5 / 142.6 |
| Same app, B | 139.8 / 142.4 | 138.5 / 141.8 |
| [Control](mac-delay.raw), A | 138.9 / 143.2 | 139.0 / 143.5 |
| Delayed copy, B | 304.8 / 313.8 | 309.0 / 312.0 |
| [Same app, final driver](mac-baseline-final.raw), A | 147.9 / 182.1 | 145.0 / 156.6 |
| Same app, final driver, B | 145.9 / 163.4 | 145.0 / 154.1 |
| [Control, final driver](mac-delay-final.raw), A | 147.7 / 158.6 | 148.2 / 165.7 |
| Delayed copy, final driver, B | 320.4 / 332.0 | 320.7 / 337.0 |

For the control only, add a 150 ms Rust thread sleep at entry to
`Listener::bind` in a disposable copy of `rust/bridge.rs`, rebuild the
release core and relink the app with that copy. The unmodified pair
passed; the delayed pair failed both rounds (exit 1). Repeated after
adding an independent 10 s launch timeout. Both verdicts held, even
though absolute timings moved. Compare within a run, not across sessions.

* [Metal PTY input to echo draw](mac-echo.raw), 20 samples each:
  reported medians 2.58 and 2.39 ms, maxima 3.18 and 2.98 ms.
* [⌘K to palette focus](mac-palette.raw): 36.8 and 39.2 ms;
  Workspaces focus: 18.4 and 19.7 ms. Two observations each.
* [Same-app comparison](mac-resources.raw), five launches per side,
  32 × 110 grid: median PTY ready 74.7 vs 70.2 ms; 1,040 KiB write/drain
  12.1 vs 11.7 ms (not paint time); idle CPU 0.01% of one core on both;
  app footprint idle 156.6 vs 156.3 MiB, after output 165.9 vs 166.2 MiB.
  Excludes children and peak. macOS logged sandbox extension failures;
  both sets completed. These probes print summaries, not individual samples.

From the repository root in an active desktop session:

```sh
make build .build/kajo-tests
v=Experiments/PersistentTerminal/validation
rustc --edition 2024 "$v/launch.rs" -o .build/launch
a=.build/Kajo.app/Contents/MacOS/kajo
b=$a
"$a" --launch-probe
.build/launch "$a" "$b" 10 > .build/launch.raw
.build/kajo-tests --compare-kajo "$a" "$b"
"$a" --typing-probe
"$a" --repository-probe
```

Set `b` to the other release executable for a comparison. The launch
driver alternates AB/BA with fresh profiles and `zsh -dfi`; each line is
round, pair (0 = discarded warm-up), side (A=0), original timing line.
Run the last two probes on each build in both orders.

For the Apple silicon comparison, build both packages from one checkout
and set `a` and `b` to the extracted SwiftTerm and Ghostty executables.
Run `.build/launch "$a" "$b" 10 --ghostty` to require the expected
renderer in every sample, including warm-ups. Older Ghostty builds
forced SwiftTerm for this probe and cannot supply candidate measurements.
SwiftTerm records first parse and the next completed renderer frame.
Ghostty records acceptance of a nonblank grid and completion of an AppKit
draw covering a nonblank row of a live shell with a PID. A blank initial
grid is not output. These are renderer completion times, not scanout.
The typing probe still uses SwiftTerm; it is not a Ghostty comparison.
The early-launch check requires both request and child creation before
AppKit finishes launching. The reported start is the kernel's time for
the child PID, not the request timestamp in the older baseline.

### Tabs and splits in both engines

27 December 2026, default branch at `5318a18` plus the `--switch-probe` added with this
section. Four runs of each build, alternating, after one of each that is not counted, in a
visible window of 1500 × 700 points ([raw lines](mac-switches.raw)). The lowest and highest
of the four runs, in milliseconds:

| | SwiftTerm | Ghostty |
|---|---:|---:|
| Another tab, p50 | 11.9 to 13.4 | 8.3 to 8.7 |
| Another tab, p95 | 22.5 to 27.3 | 23.2 to 24.5 |
| A new split's first output, p50 | 25.3 to 26.6 | 36.8 to 38.7 |
| A new split's first output, p95 | 27.2 to 29.4 | 41.5 to 42.6 |
| 100 tab switches without a pause | 268 to 277 | 738 to 775 |

The clocks stop as in the launch probe: SwiftTerm at the first finished frame in the
window, which can be blank or belong to the other pane of the split; Ghostty at a draw of
the new pane that covers text. That makes the split harder on Ghostty, by an unknown part
of the difference. After the 100 switches, SwiftTerm's last frame can still be that of the
tab before. A drawn frame is not yet on the screen. Limits for these were not set
beforehand.

```sh
"$a" --switch-probe   # about ten seconds; the window floats and leaves the keyboard alone
```

### A first start, in both engines

27 December 2026, default branch at `8e38476` plus the driver's `--fresh`, both apps built
from one checkout. Each sample starts a new copy (an APFS clone) of the app that has never
run. So its files should not be in memory and macOS should check its signature again;
neither was verified. 20 per side per round, taking turns ([raw lines](mac-first-start.raw)),
start to first output, p50 / p95 in milliseconds:

| | SwiftTerm | Ghostty |
|---|---:|---:|
| Round 1 | 347.0 / 364.5 | 401.2 / 411.3 |
| Round 2 | 346.4 / 368.0 | 403.3 / 416.5 |
| Of that, before Kajo's own code runs, p50 | 180 | 231 |

So a first start takes about 0.35 s, and Ghostty's about 55 ms longer, nearly all of it
before Kajo's code runs. Its app file is larger, 21 against 16 MB; whether that is the
reason was not looked into. In a trial the second start of a copy took 130 to 134 ms with
SwiftTerm. This is like a first start after installing, not one after a restart, when
the system's own libraries are not in memory either. No limit had been set for it; the
10 ms below are for later starts, and Ghostty would not meet them here. By the end of the
second round someone was using the Mac again; the two rounds agree.

```sh
.build/launch "$a" "$b" 10 --ghostty --fresh > .build/first.raw   # a minute and a half of windows
```

### Commands beside a busy pane and a slow plugin

28 December 2026, default branch at `7cba555` plus the probe's third part, both apps built
from one checkout. The palette, the other pane and a search
in the history are asked for from outside the main thread, so waiting for a busy one
counts. They take turns with a quiet split, a split that runs `seq` without end and must have
printed more after each sample, and a plugin whose view is open and that has not
answered yet. The lowest and highest of four runs of 40 samples each,
the builds taking turns ([raw lines](mac-busy.raw)), in milliseconds:

| | SwiftTerm, quiet | Busy split | Slow plugin | Ghostty, quiet | Busy split | Slow plugin |
|---|---:|---:|---:|---:|---:|---:|
| The palette, p50 | 11.6 to 13.2 | 13.3 to 14.3 | 13.4 to 13.9 | 12.1 to 12.6 | 13.3 to 13.7 | 12.3 to 12.5 |
| The palette, p95 | 15.0 to 15.4 | 14.9 to 15.1 | 15.3 to 15.7 | 13.8 to 15.4 | 15.4 to 15.8 | 14.8 to 16.0 |
| The other pane, p50 | 1.1 to 1.2 | 1.2 to 1.3 | 1.3 to 1.7 | 1.1 to 1.2 | 1.3 to 1.4 | 1.1 to 1.2 |
| The other pane, p95 | 1.9 to 3.1 | 2.6 to 3.1 | 3.3 to 3.5 | 2.4 to 2.7 | 3.0 to 3.2 | 2.5 to 2.7 |
| A search in the history, p50 | 3.9 to 5.1 | 3.1 to 4.7 | 3.0 to 4.1 | 6.6 to 6.7 | 6.0 to 7.2 | 4.2 to 4.5 |
| A search in the history, p95 | 6.1 to 7.3 | 6.1 to 7.7 | 6.2 to 6.6 | 7.3 to 7.8 | 7.5 to 9.1 | 7.2 to 8.0 |

**A busy pane costs Ghostty up to 1.4 ms at the median**, against the quiet split of the same
run: that much for the palette, 0.6 ms for a search and 0.2 ms for the other pane. At p95 it
is up to 1.6 ms. **A plugin that does not answer costs Ghostty no more than 0.3 ms at the
median.** The search was 2.3 to 2.4 ms faster beside it. The plugin's view makes the
panes narrower; whether that is the reason was not looked into. SwiftTerm's palette took
0.7 to 1.8 ms longer beside the plugin and the other pane up to 0.5 ms. The
clocks stop when the palette's field or the other pane has the keyboard and when the match is
selected, not at a drawn frame. Both engines keep 500 lines here and select the match in the
terminal.

On 27 December, at `47a55b2`, Ghostty took 287 to 316 ms for that search and 19 to 30 ms for
the palette. It opened a sheet then to search lines that have left the screen; since
[#222](https://github.com/yairfalse/kajo/pull/222) it searches in place. Where the time went
was not traced, so other changes since then may have a part in it, nor why SwiftTerm's search
took 3 ms then and 3 to 5 ms now. One of 23
Ghostty runs of an earlier version of this probe ended without a result, and its message was
not kept; that version could start the next step before the flood had ended. No limits had
been set.

Two changed builds each make the probe fail: one whose plugin answers at once, and one that runs
plugins on the main thread.

```sh
KAJO_DATA_DIR=$(mktemp -d) "$a" --busy-probe   # up to a minute; the window floats and leaves the keyboard alone
```

### Direct and lasting shells, on the Mac and in a Linux VM

27 December 2026, default branch at `77842b4` plus the test below. The same `/bin/sh -i`
with the same environment, once started by the app's own engine and once through a host
that keeps it running. They take turns, 31 of each per run, two runs per system: the Mac
(M4 Pro) and Ubuntu 24.04.5 arm64 in a VM on it with 6 vCPU. p50 / p95 in milliseconds:

| | [Mac](lasting-mac.raw), run 1 | Run 2 | [Linux](lasting-linux.raw), run 1 | Run 2 |
|---|---:|---:|---:|---:|
| First output, direct | 4.8 / 5.3 | 4.8 / 5.2 | 0.4 / 0.5 | 0.4 / 0.6 |
| First output, lasting | 48.8 / 80.3 | 48.7 / 82.1 | 14.2 / 15.3 | 14.0 / 15.1 |
| — of that, until it is created | 46.8 / 78.2 | 46.7 / 79.9 | 13.4 / 14.1 | 13.3 / 14.3 |
| Five typed letters echoed, direct | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 | 0.0 / 0.0 |
| Five typed letters echoed, lasting | 2.6 / 2.7 | 2.6 / 2.7 | 2.3 / 2.5 | 2.3 / 2.5 |
| Coming back to a running shell | 2.0 / 2.2 | 2.0 / 2.4 | 0.8 / 1.0 | 0.7 / 0.9 |

The clocks stop when a viewer has the rows and may type, before anything is drawn. A
lasting shell takes about 44 ms longer to open on the Mac and 14 ms on Linux, nearly all of
it to create it, and 2 to 3 ms longer to echo. Two earlier runs on a busier Mac gave about
60 ms. The limits below are for drawn frames and single keys, so these numbers neither pass
nor fail them. Where the 2 to 3 ms go was not looked into. New shells stay direct.

```sh
export KAJO_VT_LIB_DIR=$PWD/.build/persistent-vt   # and LD_LIBRARY_PATH on Linux
cargo test --locked --release --manifest-path Experiments/PersistentTerminal/Cargo.toml \
  -p kajo-host --test lifecycle direct_and_lasting -- --ignored --nocapture
```

## Linux — Ubuntu 24.04.5 arm64 VM, 4 vCPU, 6 GB, GTK4/VTE 0.76

For the later experimental pane on Fedora x86_64, see
[GTK input and frame scheduling](gtk-frame-clock.md). Different machine
and renderer; do not compare absolute times with this baseline.

XTest key injection to a verified alternating pixel, **microseconds**.
X11 is Xvfb; Wayland is a native Wayland client under Cage with pixman
nested in Xvfb, including compositor overhead. Neither measures physical
keys or scanout. Two trials per load per run, first four keys per trial
excluded, 100 measured keys per cell. Flood writes 64 copies of a
cursor-positioned line on the same PTY then sleeps 3 ms, repeatedly.

| Direct terminal | Run 1 | Run 2 |
|---|---:|---:|
| X11 quiet | [18953 / 25202](x11-1.raw) | [18513 / 24970](x11-2.raw) |
| X11 flood | 20135 / 23743 | 19283 / 23183 |
| Wayland quiet | [20698 / 31250](wayland-1.raw) | [20232 / 31678](wayland-2.raw) |
| Wayland flood | 34645 / 40576 | 34340 / 40853 |

Separate GTK test, **microseconds**, 20 commands per column per run.
First pane runs `seq 1 1000` to exit; second runs `seq 1 8000000`.
Split is one observation from dispatch until the second cursor passes row
100, before the plugin starts. For each sample require more flood output
and an outstanding plugin invocation (sleep 2 s off the GTK thread;
check the same child PID with `pgrep` before and after the samples).
Time showing 32 prebuilt entries to palette focus, moving focus to the
exited pane, then setting a query and finding a verified match in its
scrollback. These are synchronous widget operations, not input queues,
command discovery, plugin scheduling or painted frames.

| Display/run | Split | Palette | Switch | Search |
|---|---:|---:|---:|---:|
| [X11 1](x11-work-1.raw) | 30983 | 6897 / 8204 | 304 / 531 | 292 / 347 |
| [X11 2](x11-work-2.raw) | 22053 | 12075 / 13566 | 576 / 680 | 347 / 395 |
| [Wayland 1](wayland-work-1.raw) | 20308 | 2262 / 2607 | 45 / 51 | 215 / 248 |
| [Wayland 2](wayland-work-2.raw) | 21796 | 2358 / 2637 | 46 / 50 | 220 / 239 |

**The X11 palette and the X server** (27 December 2026, the same kind of VM
with 6 vCPU). GTK asks the X server where the pointer is whenever a visible widget gets a
tooltip, four questions each time. The palette set two for every row and the tab strip set
one for every tab, so opening the palette waited about 257 times for the server (9 now).
The buttons of a row are now made when it is selected, and a tab's tooltip is set only when
it changes. So many waits make the time depend on how fast the VM wakes the server, which
fits the difference between the two X11 runs above, but those runs were not traced. The
lowest and highest of four runs each, taking turns ([samples](x11-palette.raw)), in
microseconds:

| | Palette p50 | Palette p95 | Switch p50 | Switch p95 | Search p50 |
|---|---:|---:|---:|---:|---:|
| `8e38476` | 9813 to 11033 | 10201 to 11781 | 494 to 518 | 524 to 645 | 282 to 320 |
| With the change | 1096 to 1289 | 1181 to 1505 | 16 to 19 | 22 to 24 | 280 to 334 |

Each key typed in the palette rebuilds its rows, so it saves the same questions; that was
not timed. Not measured on a real PC or on Wayland, where there is no X server to ask.

Only measurement rows retained. Warnings included unavailable accessibility
bus and DRI3/EGL acceleration, Mesa Zink failure, missing XWayland,
wlroots X11 op 18 code 5, and display disconnects at teardown.
Check exit status as well as row counts. Pixel `startup` rows measure
fixture PTY readiness, including Cage startup on Wayland, not a draw.

Resource runs use five fresh app processes per file. After 1.1 s to
settle, read the shell's parent (Kajo) user + system CPU ticks from
`/proc` over two seconds and resident memory before and 500 ms after
the same 1,040 KiB payload as the Mac workload (raw PTY, 32 writes
and `tcdrain`). This is neither paint time nor macOS physical footprint.
Here `getconf CLK_TCK` was 100; one tick is about 0.5% of one core
over the interval. Zero observed ticks cannot establish zero usage.
Use medians, not tail estimates, for these small sets.

| Display/run | Grid | Idle ticks | Idle RSS KiB | Drain µs | After RSS KiB |
|---|---|---:|---:|---:|---:|
| [X11 1](x11-resources-1.raw) | 22×87 | 1 | 188212 | 26349 | 189860 |
| [X11 2](x11-resources-2.raw) | 22×87 | 1 | 188356 | 29357 | 189800 |
| [Wayland 1](wayland-resources-1.raw) | 31×100 | 1 | 201240 | 32277 | 202948 |
| [Wayland 2](wayland-resources-2.raw) | 31×100 | 2 | 201484 | 25330 | 203036 |

On Linux with Xvfb, xdotool, XTest, dbus-run-session, Cage and a private
runtime directory, build on target and use a **new** trial directory each
time. Never point XTest at a personal display.

```sh
make KAJO_ENGINE=vte build   # the app these numbers are of
v=Experiments/PersistentTerminal/validation
rustc --edition 2024 -O "$v/xframe.rs" -o .build/xframe
rustc --edition 2024 "$v/quantiles.rs" -o .build/quantiles
FRAME_PRIVATE_XVFB=1 KPT_DIRECT_ONLY=1 GDK_BACKEND=x11 dbus-run-session -- \
  xvfb-run -a .build/xframe "$PWD/.build/kajo-desktop" "$PWD/.build/x1" > .build/x1.raw
.build/quantiles direct-x11 .build/x1.raw
FRAME_PRIVATE_XVFB=1 KPT_DIRECT_ONLY=1 KPT_TEST_CAGE=cage dbus-run-session -- \
  xvfb-run -a .build/xframe "$PWD/.build/kajo-desktop" "$PWD/.build/w1" > .build/w1.raw
.build/quantiles direct-wayland .build/w1.raw
FRAME_PRIVATE_XVFB=1 KPT_RESOURCE_ONLY=1 GDK_BACKEND=x11 dbus-run-session -- \
  xvfb-run -a .build/xframe "$PWD/.build/kajo-desktop" "$PWD/.build/rx1" > .build/rx1.raw
FRAME_PRIVATE_XVFB=1 KPT_RESOURCE_ONLY=1 KPT_TEST_CAGE=cage dbus-run-session -- \
  xvfb-run -a .build/xframe "$PWD/.build/kajo-desktop" "$PWD/.build/rw1" > .build/rw1.raw
export CARGO_TARGET_DIR="$PWD/.build/cargo"
GDK_BACKEND=x11 dbus-run-session -- xvfb-run -a cargo test --locked --release \
  --features linux-desktop --bin kajo-desktop measure_workbench -- --ignored --nocapture
GDK_BACKEND=wayland WLR_BACKENDS=x11 WLR_RENDERER=pixman dbus-run-session -- \
  xvfb-run -a cage -- cargo test --locked --release --features linux-desktop \
  --bin kajo-desktop measure_workbench -- --ignored --nocapture
```

## Rules for the next comparison

Use the same hardware, display stack, shell, font and settings. Repeat
each workload A/B then B/A. Reject incorrect or stalled commands,
including waiting on the sleeping plugin. Do not pass incomplete data:
`quantiles` exits 4 on missing samples. Compare like endpoints only.

* Mac: the launch driver fails if B's p50 increases by **more than 10 ms**
  in both rounds (same-app gap at most 2 ms). Review a repeated
  p95 increase over 10 ms too; a single pair differed by 18.7 ms.
  Repeat the other probes before drawing
  conclusions; the small summaries above are context, not gates.
* Linux: block a repeated p50 or p95 key-to-pixel increase over **2 ms
  X11** or **3 ms nested Wayland**, per load. Same-app p50 and p95
  drift was under 1 ms; tails were noisier (Wayland quiet p99 reached
  58.5 ms). For GTK commands block a repeated increase over **1 ms**
  per command and display. The X11 palette counts too: the same app once
  varied by 5.4 ms at p95, but now stays within 0.4 ms (see above).
  These are manual comparison limits. Split needs more samples.

Pending: physical iPhone attach and draw (device untouched), physical
key-to-display, and a start after restarting the Mac. No inference about
Ghostty from the delayed control.
