# Hidden tabs give back their drawing buffers (macOS)

Measured on 2026-12-25, macOS 27.2.1 on an M4 Pro on battery, display at 2×, with `kajo
--tabs-probe`: six tabs in a 1500 × 700 point window, each printing for about half a
second while shown. Kajo's own code is the only difference between the builds. Two runs of
each, in the order before, after, after, before; times are medians of 30 switches:

| Measure | Before | After |
| --- | ---: | ---: |
| Footprint with one tab | 171.8 and 171.8 MiB | 172.0 and 172.0 MiB |
| Footprint with six just visited | 493.6 and 524.4 MiB | 493.6 and 493.5 MiB |
| Footprint 11 s later | 362.6 and 368.9 MiB | 126.2 and 125.8 MiB |
| Main thread held up by a switch, tabs flooding, renderer kept | 8.0 and 8.3 ms | 8.0 and 8.2 ms |
| The same, renderer given back | – | 13.3 and 13.0 ms |
| Switch to the first Metal frame, renderer kept | 28.6 and 33.9 ms | 39.1 and 36.4 ms |
| Switch to the first picture, renderer given back | – | 38.1 and 34.1 ms |
| Switch to the first Metal frame, renderer given back | – | 53.6 and 51.0 ms |
| Typing echo beside five animated tabs | 3.4 and 2.8 ms | 3.0 and 2.9 ms |
| CPU with five animated hidden tabs | 1.27 and 0.77% of one core | 1.17 and 1.17% |

Someone moved the window during the last run (before, second figures). A switch to a
frame mostly waits for the display's refresh and varies with it: over ten such rounds the
old build's medians ran from 28.6 to 37.9 ms, and over five the new build's, with the
renderer kept, from 35.9 to 39.1 ms. The main-thread figures are the steadier comparison.

A terminal out of sight drew nothing, but kept SwiftTerm's Metal renderer: up to three
drawables the size of the window, a glyph atlas and a command queue. Now it gives that
back, with Core Graphics' bitmap of the same view, after ten seconds out of the window.
Shown again, it draws as a new terminal does: Core Graphics first, then Metal.

- **The ten seconds** are there because drawing afresh costs about 5 ms more of the main
  thread. A first version released a tab as soon as it was hidden and charged that to
  every switch. Now only a return to a tab hidden for longer pays it.
- **Some memory came back before too.** Unused drawables are freed without this change: tabs that
  had printed one burst instead of half a second went from 447 to 209 MiB in the same 11
  seconds, and to 104 MiB with it.
- **One CPU reading was high.** An earlier run after the change gave 2.70% of one core; the
  other four gave 1.09 to 1.17%. It is not explained.
- **Releasing** waits for a frame still being drawn, up to five seconds if the GPU hangs.
  Leaving a tab that flooded output, with no delay, it took at most 1.4 ms over 60
  switches. After ten seconds out of sight no frame is left to wait for.
- **Other ways** gave back less. In a separate Metal program, shrinking the layer's
  drawables returned under a third of what dropping the renderer did. Dropping the renderer
  but not the bitmap left 327 to 352 MiB with the first version.

Checked: `--deck-probe` requires that a tab hidden for a moment keeps its renderer, that one
hidden for longer has no renderer or bitmap and its shell keeps running, and that new output
reaches a Metal frame when it is shown again. It failed with each of five breaks: never
releasing, releasing at once, releasing a tab that is back on screen, keeping the bitmap,
and leaving Metal off. It passes with `KAJO_RENDERER=cpu` too. Not measured: full screen, other displays, and tabs
hidden for hours.

# Launch to the shell's first output on screen (macOS)

For the matched Kajo baseline, Linux workloads and comparison rules, see
[Salomoniko desktop measurements](performance/README.md).

Measured on 2026-12-14, macOS 27.2.1 on an M4 Pro, display at 2×, with `kajo
--launch-probe`. It takes the usual launch path (settings, the publication socket, a
regular app) in a new temporary data folder of its own, and prints, in milliseconds from the kernel's
process start:

- `main`;
- the start and end of launch handling;
- the shell starting;
- the first terminal frame;
- the shell's first output, once SwiftTerm has parsed it;
- the first frame completed after that output (the output frame).

A frame already being drawn when the output came can complete after it without showing
it, so the output can appear up to one frame later than the output frame. A completed
frame is drawn, not yet displayed.

The shell is the probes' `zsh -dfi`, whose first output is its prompt. With
`KAJO_PROBE_OWN_SHELL=1` it is your own login shell, whose startup files may print
before the prompt. The probe fails if the launch did not bind the publication socket,
or if the shell did not start before AppKit finished launching. `make test-terminal` runs
it.

The runs below, made before the probe had its own folder, used a fresh `KAJO_DATA_DIR` each. The first launch of a new build is slow
while macOS checks it (975 ms to the output frame once) and is left out. Twice a run
failed because the window was not visible; another window covering it is the likely
cause, not confirmed.

Where a launch went before this change, from temporary timing lines that are not kept
(one run; two others were within a few ms), next to a bare AppKit app that only opens
the same window:

| Step | Kajo | Bare AppKit app (3 runs) |
| --- | ---: | ---: |
| Process start to `main` | 9.4 ms | 4.8–7.9 ms |
| `NSApplication.shared` (and raising the open-file limit, under 1 ms) | 48 ms | 32–39 ms |
| Kajo's model and main menu | 4 ms | – |
| AppKit finishing launch (`willFinish` to `didFinishLaunching`) | 25 ms | 21–26 ms |
| Creating the window | 21 ms | 23–30 ms |
| Settings, socket, starting the shell | 8 ms | – |
| Setting the SwiftUI content view | 21 ms | – |
| Showing the window, loading commands | 4 ms | – |
| To the first frame | 20 ms | – |

A Time Profiler trace of one launch of the build with this change (`xctrace`, 155
main-thread samples at 1 ms, CPU only) gives these figures:

- **Setting the content view:** 23 of `applicationDidFinishLaunching`'s 45 samples.
  Creating the `NSHostingView` before that took 1 sample.
- **Inside setting the content view:** 22 of those 23 samples are `NSHostingView`
  working out the window's minimum size from the view tree when it joins the window.
  Kajo's view bodies appear in 3 samples, and the terminal view's mount in 2.
- **Deferring that sizing:** switching `sizingOptions` off until after the first frame
  did not move the first frame (alternating launches: 150.4–154.3 ms as is, five after a
  cold first; 149.1–155.6 ms deferred, six). SwiftUI's layout does the work then instead.
- **The first frame's Core Animation commit:** 23 samples over 57 ms, 25 ms of which
  had no main-thread samples at all.
- **Renderer:** the first frames are drawn with Core Graphics; Metal takes over after
  them.

No cheaper way to an earlier window turned up.

With `zsh -dfi`, the shell's first output is parsed 41–113 ms before the first frame
completes in the runs below, so that frame shows it unless its drawing had begun before
then. With this Mac's login shell, its first output came 152.5–158.6 ms after
the first frame in the four "before" runs below: the shell's startup files are the
longest part of a launch, and a shell that starts sooner shows its output sooner.

So settings, the socket and the first shell moved from `applicationDidFinishLaunching`
to `applicationWillFinishLaunching`, in the same order. They now run before AppKit's
finishing and the window. Below are alternating launches of the build before and after,
five each. "Launch handling" now starts earlier, at `applicationWillFinishLaunching`, so
it is not compared.

| Shell | Measure | Before | After |
| --- | --- | ---: | ---: |
| `zsh -dfi` | Shell started | 112.7–143.9 ms | 68.4–107.1 ms |
| `zsh -dfi` | Output frame (the first frame) | 162.8–192.0 ms | 157.3–206.9 ms |
| Login shell | Shell started | 111.0–120.2 ms (4 runs) | 70.8–79.2 ms |
| Login shell | Output frame | 323.8–328.9 ms (4 runs), median 326.4 | 284.0–295.8 ms and one 482.5 ms, median 292.9 |

- **The login shell's slow run** took 480 ms to its first output, with the window up at
  178 ms. That is the shell's own variation, which no launch order removes.
- **With `zsh -dfi`,** the ranges overlap and the first frame does not move.
- **These runs** used `KAJO_PROBE_PERSONAL=1`, the switch's earlier name.

# SwiftTerm at upstream's latest (macOS)

Measured on 2026-12-14, macOS 27.2.1 on an M4 Pro, display at 2×. Before: SwiftTerm
9d0d48f (upstream b3066961 plus the curly underline fix). After: e856a31 (upstream main
at 00ff034 plus the same fix). Kajo's own code is the same in both builds. Runs
alternate between the builds, each in a fresh data folder.

| Measure | Before | After |
| --- | ---: | ---: |
| Typing echo, Metal: median of 20 samples, 4 runs each | 2.38–2.68 ms | 2.58–2.68 ms |
| Typing echo, Core Graphics: median of 20 samples, 4 runs each | 4.67–5.22 ms | 4.52–5.28 ms |
| PTY ready, `kajo-tests --compare-kajo`: median of 5 launches (range) | 132.4 ms (122.7–148.1) | 137.9 ms (125.8–140.7) |
| 1,040 KiB write until `tcdrain`: median of 5 launches (range) | 13.4 ms (11.5–14.1) | 12.3 ms (11.4–13.3) |
| Footprint after output | 166.6 MiB | 166.3 MiB |
| Idle CPU, median | 0.02% of one core | 0.02% of one core |

Each pair of ranges overlaps: these runs show no difference larger than the spread from
run to run, and they are too few to find a smaller one. The demo screen (the one in
"Kajo next to Ghostty" below), captured from each build's own window with
`screencapture -l`, is identical pixel for pixel. Not measured: full screen, where
upstream's main-thread stall fix applies, and input methods.

# A shell started before the window is drawn (macOS)

Measured on 2026-12-13, macOS 27.2.1 on an M4 Pro, against Ghostty 1.4.0, with
`kajo-tests --compare-terminal` (Kajo against Ghostty) and `--compare-kajo` (the
build before against the build after): five alternating fresh launches per app,
isolated data folders, a 1,040 KiB workload. "PTY ready" is from launching the app to
the shell (the workload) starting on its PTY. It says when the shell starts, not when
the window or a prompt is visible; neither of those was measured.

| Run | PTY ready, median (range) |
| --- | ---: |
| Kajo before, against Ghostty | 228.4 ms (207.7–233.9); Ghostty 187.3 ms (176.0–195.1) |
| Kajo before and after, same run | 224.2 ms (205.5–232.9) before; 163.2 ms (153.8–271.3) after |
| Kajo after, against Ghostty | 162.9 ms (133.5–166.9); Ghostty 180.9 ms (179.0–195.1) |
| Kajo before and after, with the socket bound first | 203.5 ms (184.6–229.2) before; 163.1 ms (149.3–179.9) after |

Writing the 1,040 KiB into the PTY until `tcdrain` returned stayed between 10 and 22 ms
for both apps in every run (the host had read it; no drawn frame is observed), and idle
CPU at 0.01–0.03% of a core.

Why it was slower: a Time Profiler trace of a launch (`xctrace`, `Time Profiler`)
showed the shell forked at about 212 ms, after `applicationDidFinishLaunching` had
ended at about 157 ms. A terminal started its process from `viewDidMoveToWindow`, in a
block queued behind the window's first frame, and SwiftUI adds the terminal view only
while rendering that frame (layout, Core Animation commit). The deck now starts a pane
when it opens it, about 105 ms in at launch; the fast renderer still waits for the
window. Restoring a workspace holds that and starts only the tab it shows; the other
tabs' panes start when first shown, as before. The view resizes a shell started early
as usual once laid out. The publication socket is now bound, synchronously and in about a
millisecond, before the first shell starts, so a `kajo` command in a shell's startup
files connects; the core's listener accepts it at once and holds the publication, on
its publication timeout, until the app serves it.

The rest of the launch, for the next round: creating the application (about 37 ms)
and the window (about 20 ms) are AppKit's; the main menu's customisation takes about
11 ms; setting the SwiftUI content view about 21 ms and SwiftUI layout during the
first frame about 30 ms.

The comparison itself had broken: its workload exited right after its output, and
Ghostty 1.4.0 quits with its last window, so the footprint after output could not be
read and the run failed. The workload now stays until that reading.

Checked: the deck probe now checks that a new pane's shell is running when `openShell`
returns, and the workspace probe that a restore starts the tab it shows and not the
hidden one; each failed when broken (no early start; a restore starting every tab).
The desktop test's zsh publishes through the CLI from its startup file, and that
publication must succeed; with the listener started after the window, it failed.
The terminal, workspace, repository, shortcut and deck probes (`make test-terminal`),
`make test` and `make test-desktop` pass. Footprints varied between runs (44–172 MiB
after output) and are not claimed. The `--typing-probe` failed in that session, for the
build before the change as well as after, with "No rendered frame after PTY echo".

## Typing echo, rechecked (macOS)

The `--typing-probe` writes one character to the shell's PTY and times until the first
frame drawn after the echo. For Metal that is the command buffer completing, on a Metal
thread; for Core Graphics (`KAJO_RENDERER=cpu`), the end of the view's `draw` on the main
thread. It starts at the PTY, not at a key press, and ends before the display shows the
frame. The median it prints is the upper of the two middle samples of 20.

A likely cause of the earlier failure is the window being off screen: SwiftTerm's frame
driver draws nothing while the app is hidden or the window is minimised or not visible,
and hiding the app during the probe gives exactly that failure. The earlier run recorded
nothing about its window, so this is not confirmed for it. The probe now waits, within
its four seconds, for the window to be on screen by the same three conditions. It
starts no sample with the window off screen, since SwiftTerm resumes drawing when the
window returns and the sample would then time the absence, and a sample that ends with
the window off screen fails naming that cause. With the app hidden through the
run, the old probe printed only "No rendered frame after PTY echo" and the new one names
the cause. Hiding it for half a second of a sample failed with or without the start
check: no frame came within that sample's second, so no run showed a slow sample passing.

Measured on 2026-12-14, the same Mac, 20 samples per run. The change leaves the timing
itself as it was; its runs include the revisions of this change.

| Build | Metal, median (max) | Core Graphics, median (max) |
| --- | ---: | ---: |
| 51e8326, the shell started before the window | 2.39 and 2.47 ms (2.91–2.99), two runs | not run |
| with this probe change | 1.90–2.49 ms (2.70–3.81), eight runs | 3.88–4.69 ms (4.54–6.64), three runs |

An earlier round measured 2.52 and 2.47 ms for Metal. Ghostty was not measured this
way, so this is not a comparison with it.

## Kajo next to Ghostty, the same screen

The same demo (box drawing, blocks and shades, the sixteen colours, bold, italic, dim,
inverse, the underline styles, wide characters, a Powerline wedge) in both windows,
captured with `screencapture -l` of each app's own window: Kajo's lines join, its
blocks fill, its heavy lines are heavy and its cursor is the Signal block. One
difference: a curly underline (SGR 4:3, which editors use for spelling and
diagnostics) is a wave in Ghostty and reads as dots in Kajo. SwiftTerm's Metal
renderer (`appendUnderlineSegments`) draws a wave as flat segments one amplitude long,
four per wavelength, each at its own height, so they do not join. That is a change to
SwiftTerm, not to Kajo.

The fix is proposed upstream as migueldeicaza/SwiftTerm#899, and Kajo takes it from
the fork until then (`docs/terminal.md`). The same demo in the same window size at
2×, captured from a build of 918083c (before) and from a build with the fork: "curly" is underlined
by a joined wave instead of dots. The two captures differ in 643 pixels: 131 in that
underline (one row of cells, 5 pixels tall), and 512 in the cursor, a 16 × 32 block
that blinked on in one capture and off in the other. Nothing else in the window
changed. The captures were taken on this Mac and are not kept in the repository. The
fix is to the Metal renderer, which Kajo uses unless `KAJO_RENDERER=cpu` is set or
Metal is unavailable; the Core Graphics renderer still restarts its wave in every
cell and is not changed.

# A visual pass over the plugin views (macOS)

`kajo --views-probe` (`make probe-views`) opens Git Graph, Open Work, Toimija: Work,
Sykli: Proof Status, Ohjaa: Knowledge and Vessa: Digest on a disposable demo
repository (a merge, a tag, an unmerged branch, an agent's worktree) and
checks that each available view opens with rows. Missing tools are reported
as skips. `make probe-views` saves images to `.build/views/<view>.png`.
When invoking the probe directly, set `KAJO_PROBE_IMAGES` to an absolute
directory to save images; otherwise it only checks the views.
Open Work, Knowledge and Digest can show personal data, so the probe only saves their
images if you explicitly set `KAJO_PROBE_PERSONAL=1`.
It draws only its own window with `cacheDisplay`, so it needs no
screen-recording permission; the terminal itself, drawn with Metal, renders
blank there.

Looking at the images on 2026-12-03 led to these changes:

- Work: independent branches joined one line early and read as a chain;
  its tips now keep their own column down to the base
  (`graph::layout_meeting_at_parents`). Zero counts read as words; a partial
  report says what Toimija could see rather than claiming nobody is working.
- Proof Status named each branch three times (a mark, the label, the
  detail) and put four per-branch warnings on top as rows; the branch is now
  named once, a warning about one branch is in that branch's detail, and the
  view is compact instead of a tall empty text box. Hover over a truncated
  row to read its full detail, including any branch warning.
- Rows with marks use the interface font, and their marks follow the label
  except beside a graph, where they lead as git's names do. PR titles no
  longer wrap in monospace.
- Git Graph: the graph cell keeps room for `+N` only when lanes were left
  out, and a remote's `HEAD` alias is not a mark.
- Digest times read `2026-12-03 01:00 UTC`.

# Git Graph on a laid-out graph (PR #37)

Measured on 2026-12-03, macOS 27.2 on an M4 Pro, with `kajo plugin run
kajo.git history` from a release build, against six real clones of
different sizes (named here only by their shape). Times include starting
the plugin process; one run each, not a distribution.

| Clone | Branches / worktrees | Rows | Widest column | Lanes left out (most) | Reply | Time |
| --- | --- | --- | --- | --- | --- | --- |
| A (this repository) | 26 / 4 | 201 | 3 | 0 | 162 KB | 643 ms |
| B | 63 / 3 | 201 | 6 | 0 | 171 KB | 355 ms |
| C | 70 / 3 | 201 | 5 | 0 | 169 KB | 361 ms |
| D | 105 / 30 | 201 | 15 | 9 | 313 KB | 386 ms |
| E | 39 / 12 | 201 | 5 | 0 | 190 KB | 368 ms |
| F | 20 / 4 | 83 | 6 | 0 | 82 KB | 306 ms |

Before, Git Graph read `git log --graph` from HEAD only (80 commits) and
dropped every lane once a row passed 160 characters; clone D's widest row
was 42. Now every local branch and worktree head is laid out by
`kajo::graph::layout`, 16 columns are drawn and the rest counted.

The GTK drawing was checked by rendering the pane's own cells for a demo
repository (a merge, an unmerged branch, a tag and an agent worktree) to an
image under Xvfb; that showed a lane drawn above HEAD before HEAD's row,
fixed by leaving a reserved lane undrawn until its commit. The macOS drawing
was type-checked and exercised by `make test-desktop`, not seen as pixels:
this Mac's terminal has no screen-recording permission.

# macOS verification of the shared deck (PRs #21–#24)

The Swift changes in #21 and #24 were finished on Linux and had never
been compiled or run on a Mac. This round built `8088942` (the merge of
#24) on macOS 27.2.1, Apple M4 Pro, 24 GiB, arm64, Swift 6.4.2.

## Results

| Target | Result |
| --- | --- |
| `make build` | Built, with no compiler errors or warnings |
| `make test` | 84 lib, 3 contract and 9 git_plugin tests; Swift harness 15 of 15 |
| `make test-desktop` | 15 of 15 |
| `make test-terminal` | 15 of 15 at `8088942`. With the deck probe: 20 of 20 in three runs (the last after the status-line fix), and one run that stopped at the shortcut probe (below) |
| Linux, after the status-line fix (Lima `linux-dev`, Xvfb) | fmt and clippy clean; GTK unit tests 16 of 16, the GTK integration test 1 of 1, terminal tests 4 of 4 |

| Interaction | Measured |
| --- | ---: |
| ⌘K to palette search field focused | 19.6–23.6 ms |
| Workspaces to search field focused | 15.7–18.0 ms |

These come from the repository probe, which polls every 5 ms, across
three runs.

## The manual checks, as a probe

The checks listed for doing by hand now run as `kajo --deck-probe`, in
the real app, in an isolated data folder and without taking the
keyboard. It types into the shells and presses menu shortcuts.

| Check | Result |
| --- | --- |
| Find, then ⌘T or ⌘D: the find bar closes and the old pane's match clears | Pass |
| Find, then `kajo attention` run in another pane: nothing moves in the focused pane (focus, Find, its match, its size); then ⌘⇧N moves focus there, closes the bar and clears the match | Pass, after the fix below |
| A pane runs `printf '\e]0;bye\a'; exit`: it stays ended, including when a view sent before the exit arrives afterwards | Pass |
| Save a workspace with one ended tab and a tab whose first pane ended: only the live split is saved, and restoring brings it back as its tab's only pane | Pass |
| Return names a split's panes "… (first pane)" and "… (second pane)"; the workspace picker lists live workspaces most recent first and leaves ended ones out | Pass |

The attention request is the real `kajo attention` command, typed into
the second pane and sent through the app's socket.

## Found: a status message resized every terminal

On both desktops, a status message added a line under the terminals and
took it away when dismissed. An attention request from another pane
("A terminal requested attention. Press ⌘⇧N to go there.") therefore
took a row from the pane you were working in (33 to 32 rows, 536 to
512 pt). Every visible shell got a resize, full-screen programs
redrew, and SwiftTerm cleared the selection, here the Find match.

The check found it only once the window was laid out before checking:
it failed 10 of 10. With the line given a fixed slot it passed 10 of 10.
The line is now always there, on both desktops, and shows a message,
the keyboard hints or nothing at one height (DESIGN.md says so now). On
Linux the message no longer wraps onto more lines; it is shortened in the
middle, with the whole text in its tooltip, as on macOS. A GTK test keeps
the line's height equal with the hints, a short message, a long one and
nothing.

The active pane's own notice ("Session ended", "Terminal needs
attention") still appears as a line of its own when the pane it belongs
to ends or asks.

Each check was broken once, to make sure it can fail:

| What was put back | Check that failed |
| --- | --- |
| The old Find order in `open()` | Find, then open |
| The old `nextAttention()` | Find, then ⌘⇧N |
| The status line that comes and goes | Find, then `kajo attention` |
| The old `update(from:)` | Ended pane |
| Saving ended panes | Saved layout |
| A different second-pane title | Return |
| Reversing the picker's order | Workspace picker |

The first version of the ended-pane check passed three times with the
old `update(from:)` back. It waited for the real title and exit, whose
order rarely produces the stale view, so it could not fail. It now also
hands the pane a view taken before the exit, which is the case the fix
handles.

## Limits

- The shortcut probe timed out once at "⌘J to run the plugin command" in
  nine full `make test-terminal` runs, and never in about 90 targeted
  runs (alone, under full CPU load, after the repository probe). Its cause
  is not found; the probe now reports which step stopped (PR #26).
- Find highlights are checked through SwiftTerm's selection state, not
  by looking at the screen.

# Look, speed and repositories (PR #13)

Baseline: `149521f`. Everyday terminal work, Return, workspaces and live
settings already worked on both desktops, and the native probes passed.
What was missing was the visual identity and responsiveness. The app wore
Atom's One Dark whatever theme was chosen. Swift and GTK carried separate,
already drifted palettes. The title bar read "PluginsReturnGit Graph", and
the palette and Workspaces were sliding sheets. Git Graph opened a folder
browser whenever the focused shell was outside a checkout. A code review
also found eight defects, listed below.

## Changes

- **One palette** in `rust/theme.rs`: Kajo Ink (default), Kajo Paper and
  Neutral Dark. Window chrome is derived from the final terminal colours, so
  custom colours carry the frame with them. Both desktops render from it.
  See [DESIGN.md](../DESIGN.md#in-the-application) for the colour roles.
- **Chrome**: theme-following title bar, flat tabs and a 2 px focus bar on
  the active tab and pane. Spaced title-bar actions plus a **Commands** key
  cap, and a one-line keyboard hint until "Got it". Instrument panes sit on
  the raised rail.
- **Overlays**: the palette and Workspaces float over the terminal, take
  focus at once and return it to the originating pane.
- **Repositories** in `rust/repositories.rs`: the worktrees of live shells,
  then saved and recent workspaces, then Workshop. Git Graph offers them
  instead of a folder browser and can switch repository in place.
- **Settings** preview appearance on open panes; Close restores the saved look.
- **Review fixes**:
  - Review Changes refuses repo-configured Git filters (`git status` alone ran them).
  - The listener survives transient `accept` errors.
  - Inspections share one 10 s Git deadline, and the CLI waits 20 s.
  - Eight bounded workers serve publishers concurrently.
  - `kajo open` returns only when the app accepts publications.
  - A full Return store evicts old tool output across workspaces before refusing.
  - JSON keeps member order and marks duplicate keys.
  - The bridge refuses unknown keys and contains Rust panics.
  - The core decides Return's sections and labels for both desktops.

## Measurements

macOS 27.2.1, Apple M4 Pro, 24 GiB, arm64, Swift 6.4.2. Baseline is the
installed `149521f` bundle; candidate is this branch.

| Interaction | Baseline | Candidate |
| --- | ---: | ---: |
| ⌘K to palette search field focused (3 runs) | 330.5, 337.6, 559.7 ms (sheet) | 22.1–32.6 ms (overlay) |
| Workspaces to search field focused | sheet (not timed) | 13.1–33.3 ms |

Both figures come from probes in the real app that poll every 5 ms. The
baseline was measured with a timing line added to its own terminal probe,
in a throwaway worktree. `kajo-tests --compare-kajo` (five alternating
isolated launches per build, run twice) found PTY readiness of
216.0/241.6 ms median for the baseline and 229.1/221.4 ms for the
candidate, with overlapping ranges. Idle CPU was 0.00–0.05% for both.
Metal-renderer footprints varied between runs (37–157 MiB). No startup or
memory change is claimed. The candidate grid has one row fewer on first
launch because the keyboard hint line is visible.

## Verification

- macOS: `cargo fmt --check` and Clippy with warnings denied. `make test`:
  38 core tests, 9 Git plugin tests, and the Swift harness, which now
  decodes every bridge call under the strict schema, including the palette
  and repositories. `make test-terminal`: 14 native checks, including
  `--repository-probe` for the chooser, the in-place switch, overlay focus
  and theme following. `make test-desktop`: 15 checks, including `kajo open`
  readiness.
- Linux, aarch64 Lima guest, X11 under Xvfb, on merge `9153af8`: `cargo fmt
  --check`, Clippy with `linux-desktop` and warnings denied, 37 core and
  8 Git plugin tests (the reftable case needs a newer Git), and `xvfb-run
  make test-desktop test-terminal` with 1 + 13 + 3 tests. New GTK tests
  cover Ink and Paper chrome, the repository chooser, palette focus, the
  settings preview and the hint line.
- Each new check was broken once and seen to fail.

## Limits

Wayland, Intel Macs and GNOME Shell window management were not tested. The
macOS list selection keeps the system accent colour, which is the platform
convention. Shells now inherit a raised open-file limit (see
[terminal](terminal.md#shells-and-layouts)). In this round, before
[Projects](git-plugin.md), the Linux Git Graph window hosted a chooser.
The screenshot documented opening it outside a checkout; the probe used
**Git Graph for Another Repository**.

## For future instruments

Offering known targets (open shells, workspaces) beat asking for a path.
A future instrument contract could declare "needs a worktree" and let the
host supply this list. The palette now serves as a generic chooser
(`PaletteMode`), which is a natural seam for instrument arguments.

# Earlier round: everyday terminal and Return verification

Baseline: `e56fb47`, the previous default-branch tip. It already had native
SwiftTerm and VTE terminals, independent panes, terminal find, authenticated
local publication, Git instruments and optional Toimija integration. The
existing native probes passed on macOS and Linux/X11. The biggest continuity
gap was that published results and requests could be inspected immediately,
but there was no durable way to return to them or leave a personal note.

The native frontends now follow the active shell's local directory when
opening a tab or split, without moving that shell's durable workspace.
They offer a plain-directory opener, clearer palette matches, and live
appearance and scrollback settings. Return keeps the terminal available and
opens deliberately. Its checkpoint records the revision and sequence shown
to the operator; it does not include publications that arrive while the
view is being read. A missing revision stays unavailable. Attention is
separate from review and does not authorize anything.

The native font chooser lists installed monospace families alongside
Automatic. It uses the existing editable setting: a choice changes the
draft, and saving applies it to open panes without restarting their shells.

The shared Rust store is local, bounded, and atomically replaced. It keeps
human-authored notes separate from explicitly submitted tool output. It
keeps small rendered inspector snapshots rather than replaying a plugin
or rereading a mutable source. There is no background Git watcher, terminal
recording, model, or new listener. Same-user IPC and live pane tokens permit
routing; they are not a sandbox or proof of publisher identity.

Named and recent workspaces support switching to a live pane without
spawning another process, or explicitly restoring a saved tab and split
layout into fresh shells. Forgetting a workspace removes only the
navigator entry. See [Workspaces](workspaces.md). Native settings also
apply cursor shape, line spacing and optional file-defined colors to
existing panes. Palette abbreviations are a fallback below literal matches.
The desktops can stack panes or put them side by side, and can reorder tabs
without disturbing the shells in those tabs.
The Workspaces picker shows durable attention on saved, recent, and open
workspace rows. It remains usable if attention history is unavailable.
The portable preferences CLI previews imports before writing them, preserves
the receiving machine's shell setting, and does not transfer runtime state.
Return can compare observed Git working-tree counts with the checkpoint
and list the terminals last observed live in that workspace. Opening
one of those terminals focuses its existing shell.
When a publication or request came from a still-live pane, its row offers
the same jump. The association uses separately generated, noncredential
references. A request's durable dismissal clears only its own current
badge, never a newer request's badge. Natural PTY exits are recorded with
the known status; they are not evidence that a process is active.

## Measurements

Measurements below used the first native Return candidate, before the
workspace navigator and expanded appearance controls.

macOS 27.2.1 (26B131), Apple M4 Pro, 24 GiB, arm64 development build host,
Swift 6.4.2. The harness alternated five fresh launches per application with
isolated data directories. Both app bundles were ad hoc signed and used the
same 33×110 PTY grid and 1,040 KiB workload. Startup is launch-to-child
readiness, not a cold filesystem boot, login-profile measurement, or first
pixel. Drain measures the PTY writer, not complete rendering. Physical
footprint is the app process after one second idle and 0.5 seconds after
output; this is not peak or child-process memory.

| macOS metric | Baseline | Candidate |
| --- | ---: | ---: |
| PTY ready, median (range) | 182.4 ms (162.1–605.6) | 176.9 ms (171.6–190.1) |
| PTY write and drain, median (range) | 9.5 ms (8.6–10.8) | 10.4 ms (9.8–11.1) |
| Idle CPU, median percent of one core | 0.01% | 0.01% |
| Idle physical footprint, median | 131.7 MiB | 131.8 MiB |
| Post-output physical footprint, median | 135.0 MiB | 135.0 MiB |
| PTY input to rendered Metal echo, median of 20 | 2.52 ms | 2.47 ms |

An intermediate build raised macOS scrollback from 500 to 10,000 lines
and retained about 10 MiB more after output. The final build preserves
the platform defaults (500 on SwiftTerm, 10,000 on VTE); explicit limits
are portable. The final timing ranges overlap and the baseline has a
startup outlier. These samples do not establish a startup or rendering
speedup.

A repeat after adding Workspaces and custom appearance controls found
168.2 vs. 176.9 ms median to PTY readiness (baseline vs. candidate), and
134.8 vs. 135.2 MiB median after output. The ranges overlap and this small
sample does not establish a startup regression.

The packaged layout candidate, including both split directions and tab
reordering, measured 173.2 ms to PTY readiness (baseline 182.0 ms),
11.1 ms to write and drain the workload (baseline 12.0 ms), and 135.1 MiB
after output (baseline 135.0 MiB). Both builds measured 132.0 MiB idle
and 0.01% idle CPU. Each timing range overlapped the corresponding
baseline range.

After adding pane links and exit observations, a repeat with
`KAJO_RENDERER=cpu` on both builds measured the following medians over
five alternating launches per build. The shell and output fixture were
the same as above. Automatic-renderer runs produced inconsistent
footprints and are not used for a memory comparison.

| macOS CPU renderer | Baseline | Candidate |
| --- | ---: | ---: |
| PTY ready (range) | 181.6 ms (151.5–199.0) | 196.6 ms (161.0–201.3) |
| 1,040 KiB PTY write and drain (range) | 4.7 ms (4.0–16.7) | 9.5 ms (4.0–11.9) |
| Idle CPU, percent of one core at reported precision | 0.00% | 0.00% |
| Idle physical footprint | 25.4 MiB | 25.4 MiB |
| Post-output physical footprint | 133.6 MiB | 135.5 MiB |

The candidate medians for readiness and drain were higher, but the
ranges overlap in this small sample. This does not establish a
repeatable timing regression or speedup.

A later repeat against the packaged settings and Workspaces candidate
(`7cb1048`) used the same CPU renderer, 33×110 grid, and five alternating
launches per build. PTY readiness was 179.4 ms (166.3–185.3) on the
baseline and 180.3 ms (162.4–187.8) on the candidate. Output drain was
11.1 ms (9.5–13.0) versus 11.0 ms (5.9–12.6). Idle footprint was 25.2
versus 25.6 MiB; post-output footprint was 135.4 versus 135.8 MiB.
Both reported 0.00% idle CPU at the displayed precision. This repeat did
not reproduce the earlier difference in medians.

Linux: arm64 Lima guest on the same host, kernel 6.8.0-151-generic,
four guest CPUs, GTK 4.14.5, VTE 0.76, Xvfb. Three fresh runs of each
binary opened zsh with an isolated startup file. Measurements sampled
the main process through `/proc` for two seconds after one second of
settling. Replacing the 25 ms GTK mailbox timer lets the main loop sleep
until a bounded queue receives an event.

| Linux idle metric, median | Baseline | Candidate |
| --- | ---: | ---: |
| CPU ticks per two seconds (100 Hz) | 1 | 1 |
| Voluntary context switches per two seconds | 98 | 28 |
| RSS | 184,316 KiB | 184,556 KiB |

The Linux result shows fewer idle wake-ups in this fixture, not a
measurable CPU reduction. Tab/split creation, palette opening, switching,
lookups, and search were exercised where
covered by the probes but were not independently benchmarked. No timing
or resource claim is made for those operations.

An independent X11 run on candidate `6727a7e` verified pixel-for-pixel
alternate-screen restoration within the terminal interior, and a cursor
report at column 7 after printing a combining sequence, CJK character,
and emoji. A 5.6 MB burst reached the following OSC title in 1.209 s
(including keyboard injection); the same PTY accepted another command.
This is a single bounded drain-and-liveness check, not a throughput
comparison. An isolated OpenSSH loopback PTY received input and mirrored
the local grid change from 23×79 to 29×99 before exiting with status 23.
Incorrect expected screen, cursor, title, and resize assertions each
failed independently. These checks do not cover remote hosts or Wayland.

An X11 soak of the preceding `b3d11aa` package in the four-CPU Lima guest
ran for five minutes. Each cycle opened a tab and a split, confirmed their
closure, and emitted 1,200 lines on the original zsh PTY. The original PID,
start time, and a shell-local variable survived all 30 cycles; all 60
temporary shells were reaped, and no zombie children appeared in samples.
Desktop RSS rose from 243,148 KiB before the cycle to 295,788 KiB at 50 s
and 296,360 KiB at 300 s. File descriptors were 15 initially, 17 after the
last cycle, and 15 after the final shell exited. These are sampled process
values under Xvfb/software rendering, not peak memory, a leak guarantee,
or a baseline comparison.

The final Linux package repeated the workload for 61 seconds. It completed
six cycles, reaped 12 temporary shells, and retained the original shell
until its deliberate exit. Desktop RSS was 243,416 KiB initially and
294,948 KiB after the sixth cycle; the last two settled readings differed
by 8 KiB. File descriptors returned to their initial count of 15 after
the final exit, and no zombie children appeared in samples.

## Validation and limits

- macOS: `cargo fmt --check`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`, and
  `make build test test-desktop test-terminal package`. The native
  probes exercised an interactive zsh PTY, split isolation, tab
  names, resize, keyboard find, live appearance, palette matching,
  focused Git history, and publication without focus theft. An
  unavailable configured shell and corrupt Workshop data did not
  prevent a real shell or local IPC. The extracted arm64 bundle passed
  deep, strict code-signature verification and the enclosed CLI ran.
- Linux: `cargo fmt --check`, `cargo test --workspace`,
  feature-enabled Clippy with warnings denied, `make build package`,
  and `KAJO_TMUX_PROBE=1 xvfb-run -a make test-desktop test-terminal`.
  The X11 probes exercised zsh, Vim, tmux attachment, resizing,
  Unicode clipboard/paste, directory inheritance, keyboard focus,
  Return and settings, plugin and inspector behaviour, and Return
  persistence across process restart. The extracted aarch64 archive
  contained the desktop entry and icons and linked to the expected
  GTK/VTE runtime libraries. The desktop-entry validator was unavailable.
- Neither run establishes Wayland, Intel, remote SSH, IME, screen-reader,
  sleep/wake, every TUI/agent, or subjective visual-accessibility coverage.
  The Xvfb guest lacked an accessibility bus and hardware acceleration.
  A separate Wayland capability check found client/server libraries but
  no running compositor or usable display socket in the guest.
  No external release was published.
- Additional macOS and Linux/X11 probes checked live workspace reuse,
  on-demand saved layout restoration, missing directories and Forget.
  They exercised real stacked PTY geometry and tab reordering while
  the shell was live.
  The macOS probe exercised bash and live custom color, cursor and
  line-spacing changes; GTK tests checked that settings update and reset
  the existing terminal widget.
- Both frontends recorded a real PTY exit with status 37 without turning
  it into an attention request. AppKit exercised two requests from one
  shell and checked that only dismissal of the current request cleared
  the badge. The GTK regression covers the same dismissal behavior and
  early attention before VTE reports the child PID. Restoring the old
  PID condition made that test fail at request routing.
- The GTK Workspaces widget test opened the initially selected row
  without typing and separately checked the durable indicator and the
  unavailable state. The macOS workspace probe checked the durable
  attention lookup as it reopened and forgot a saved layout. The GTK
  font-choice test activated a real Pango-listed fixed-width family and
  reset the draft to Automatic. AppKit's system catalog resolved Menlo
  among 11 fixed-width families on the test Mac.
- Both packaged CLIs ran preferences export and import in disposable
  profiles. Tests checked preview without a write, explicit apply,
  rejection of imported shell paths, and preservation of the target
  machine's shell and malformed local settings.
- Return retains explicit records, observed exits, and Git snapshots,
  not a continuous log of processes or Git activity. Equal working-tree counts do not
  prove that any files are unchanged. Layouts do not
  restore live processes, scrollback, or exact divider positions. Custom
  colors are configurable in the preferences file, not a visual theme editor.

See [installation](install.md), [configuration](configuration.md),
[shortcuts](shortcuts.md), and [Return](return.md) for working examples.

## For future instruments

The existing JSON tree and read-only Git inspectors were enough to give
Return evidence without a new runtime. The useful boundary is an immutable
view plus its origin, not a replayable command. The next phase can evaluate
stable result references, a common return-to-origin contract, and richer
evidence retention policy when real new instruments need them. It need
not turn shell activity into recorded events to do that work.

## Fedora Wayland terminal output

On Fedora 45 with GTK 4.24.2, VTE 0.84.1 and GNOME Wayland at 60 Hz,
`make compare-terminal` ran Kajo from `02f0c79` and Ghostty 1.3.1.
Each app had two isolated launches and 40 measured PTY writes after
warm-up. Both used Noto Sans Mono at 13 points and a steady bar cursor.

| Interval | Kajo median / p95 | Ghostty median / p95 |
| --- | ---: | ---: |
| PTY write to observed Wayland buffer commit | 1.44 / 1.62 ms | 2.89 / 3.76 ms |
| PTY write to compositor presentation | 17.87 / 25.44 ms | 21.56 / 38.51 ms |

The probe starts at the PTY write and uses the compositor's monotonic clock
for presentation. Timing of physical key events, input methods, shell line
editing and sustained output remains open.
