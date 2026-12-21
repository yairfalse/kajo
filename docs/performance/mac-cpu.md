# Mac CPU under sustained output

With one million numbered lines, the opt-in direct pane used **70% less
process CPU** and reached the final draw **27% sooner**. This compares
`cab3e4f` plus the fixed probe (base) with the same Swift object linked to
the changed Rust worker (after). M4 Pro, macOS 27.2.1, 2×, optimized builds,
one visible window at a time. Medians of six runs per build:

| Fixed output | Base | After |
|---|---:|---:|
| Kajo CPU during the command | 1.649 s | 0.490 s |
| Wall time through draw | 1.406 s | 1.025 s |
| Whole-run CPU including generator | 3.125 s | 1.600 s |

Kernel time dominated the baseline. A separate stack sample caught the
worker in poll, read and child-status checks. While a screen change is
already waiting to be drawn, another readable PTY event now gives the
writer 50 µs to accumulate more bytes. The worker skips this pause for
wake events, hangup, pending input or replies, and near the frame deadline.
This is a requested sleep, not a bound on OS scheduling. Input arriving
during it can wait. No changes to the hosted path or SwiftTerm.

## Responsiveness

In the [mixed workload](mac-mixed.md), each run schedules 40 inputs while
another pane floods. Medians across runs, including the median of each
run's p95 scheduled-input-to-draw time, **not** pooled percentiles:

| Other work | Runs/build | Whole-run CPU | Line advance | Typing p95 |
|---|---:|---:|---:|---:|
| Flood + inspector | 8 | 9.95 → 7.28 s | 2.44 → 3.31 M | 4.296 → 4.520 ms |
| Flood alone | 2 | 9.05 → 6.29 s | 2.54 → 3.55 M | 2.975 → 2.305 ms |

Combined CPU fell 27% while inspector updates went from 113 to 116.
The small combined typing penalty varied by run; neither case establishes
a latency guarantee. This does not measure same-pane typing during output,
physical keys, display scanout or battery energy.

## Reproduce

Build with [make mac-pane](../terminal.md#opt-in-appkit-pane-100), keep
the window uncovered and alternate builds in the orders below.

```sh
/usr/bin/time -p .build/kajo-mac-pane --native-load=fixed
/usr/bin/time -p .build/kajo-mac-pane --native-load=both
/usr/bin/time -p .build/kajo-mac-pane --native-load=flood
```

Fixed runs send `/usr/bin/seq -f '%.0f' 1 1000000` in a disposable zsh.
They check the last two lines and a success marker on a drawn frame,
not every intermediate row. Wall and process user/system times in µs
run from submission to observing that frame (`getrusage(RUSAGE_SELF)`
excludes the generator). The final three columns are whole-run seconds
from `time -p`, including startup and shutdown. CPU is user + system
per run before taking the median. Mixed rows give scheduled and post-commit
echo p95 in µs, numbered line advance, observed JSON updates and flood
draws. These are all runs in the comparison series. Profiling and tuning
trials are separate; an interrupted timing sample and two trials that
lost the visible grid were not used.

```text
fixed 110x34
i name wall-us user-us system-us draws real user sys
1 base 1349545 475417 1146236 162 2.13 0.78 2.26
2 after 1026334 181531 278103 123 1.94 0.50 1.08
3 after 1048659 196063 294159 126 1.74 0.52 1.09
4 base 1390830 464035 1174512 167 2.12 0.78 2.33
5 base 1304888 455094 1094433 157 2.03 0.77 2.17
6 after 1021438 193042 284008 123 1.71 0.52 1.07
7 after 1051412 212556 316420 126 1.75 0.53 1.12
8 base 1592055 534341 1269662 189 2.36 0.87 2.49
9 base 1426738 487868 1224107 171 2.12 0.80 2.40
10 after 1023516 197359 297067 123 1.73 0.53 1.08
11 after 1015774 200426 289371 122 1.71 0.51 1.08
12 base 1420873 475308 1185056 171 2.13 0.80 2.34

both 54x16
i name scheduled echo lines inspections draws real user sys
1 base 4149 1833 2452262 113 485 5.00 3.63 6.52
2 after 4226 3536 2946739 116 481 4.97 3.24 3.91
3 after 3841 3728 3384748 116 485 4.96 3.23 4.08
4 base 4694 3030 2479032 113 485 4.97 3.55 6.57
5 base 5651 2759 2428146 113 484 4.97 3.54 6.40
6 after 5224 2819 2956253 117 482 4.97 3.23 3.86
7 after 6229 4105 3290743 116 485 4.97 3.25 4.14
8 base 4189 2492 2329885 114 484 5.01 3.55 6.37
9 after 4062 2705 3321158 115 485 4.98 3.18 4.07
10 base 2759 2655 2457068 114 484 4.98 3.57 6.39
11 base 4715 4222 2245628 113 482 4.99 3.56 6.11
12 after 5183 2489 3325380 115 486 4.96 3.23 4.03
13 after 2929 2828 3343826 116 485 4.97 3.21 4.09
14 base 3332 2456 2521656 114 484 4.99 3.59 6.34
15 base 4402 1969 2331849 113 485 4.96 3.63 6.51
16 after 4813 2842 3261884 115 484 5.07 3.30 4.09

flood 54x16
i name scheduled echo lines inspections draws real user sys
1 base 3118 985 2407432 0 481 4.99 2.47 6.28
2 after 2049 300 3574200 0 486 4.99 2.06 4.23
3 after 2561 285 3519597 0 485 4.96 2.10 4.18
4 base 2832 325 2668624 0 485 4.97 2.60 6.75
```
