# Terminal integration decision

Kajo is moving to one terminal engine, libghostty-vt. Since 0.3.0 every new pane uses it, on an Apple silicon Mac and on Linux, in the downloads and in builds from source. SwiftTerm is the engine on an Intel Mac and the way back on Apple silicon; VTE GTK 4 is the way back on Linux. SwiftTerm and VTE each own the PTY, terminal state, and rendering. Kajo supplies the explicit shell or agent command and starting directory; workspace loading and Git inspection are separate from terminal I/O. SwiftTerm is pinned in `Package.swift` and `Package.resolved` and builds with the macOS Command Line Tools. For now it comes from the `kajo-2` branch of the fork yairfalse/SwiftTerm: upstream's main at 00ff034 plus the curly underline fix proposed upstream as migueldeicaza/SwiftTerm#899, and nothing else; it is the head of #899 at the time. The fork's `kajo` branch holds what Kajo pinned before (upstream b3066961 plus the same fix). These branches are the only thing that keeps the pinned commits fetchable, so they are never rewritten or deleted, even if #899 changes. Once #899 is merged, Kajo goes back to upstream. Upstream's newer SwiftTerm lets a program in the terminal set the mouse pointer over it (OSC 22), as Ghostty 1.4.0 does, and Kajo takes that (the owner's choice, 2026-12-14). A shape stays until the program sets another, leaves the alternate screen, the terminal is reset, or the pane's shell exits. Kajo refuses one shape, `none`, which would hide the pointer: SwiftTerm hides it over the whole terminal view, Kajo's find bar and palette included, which sit on top of it, and Ghostty has no such shape either. `--terminal-probe` checks that a program can set the pointer and put it back, but not hide it.

## Where Salomoniko stands — 28 December 2026

**Decision, by the owner: Ghostty's engine becomes the default.** On Apple silicon a build
from source uses it for every pane since [#219](https://github.com/yairfalse/kajo/pull/219),
and on Linux, on arm64 and x86_64, `make build`, `run` and `install` do the same. On the
evening of 28 December the owner decided that the Linux packages contain it too:
`make package` and the Debian and Fedora recipes put the approved library in them, with
the notices of every project compiled into it. An earlier version of this page, and a comment on
[#107](https://github.com/yairfalse/kajo/issues/107), said the owner had decided against a
switch. That was recorded wrongly.

This describes 0.3.0. The timings below are older and name their commit.

| Target | Default | What is left to do |
|---|---|---|
| macOS arm64 | **Ghostty**, in 0.3.0 and in builds from source | Not done before 0.3.0, by the owner's decision to release: a day of real use by a person, the first with scrolling, Find and Option keys in a Ghostty pane. Also memory after output explained; an input method and VoiceOver tried by a person; an install on a Mac without developer tools |
| Linux arm64 and x86_64 | **Ghostty**, in the packages and in builds from source | The work since #225 and a screen reader tried by a person, on x86_64 and under Wayland; key echo on x86_64 timed again under X11, after #207; timings on a real screen |
| Intel Mac | SwiftTerm only | An engine qualified for it. The build refuses the Apple silicon library |
| iPhone | Experimental | A real iPhone and an independently powered host ([#103](https://github.com/yairfalse/kajo/issues/103), [#105](https://github.com/yairfalse/kajo/issues/105)). Everything measured so far ran in the simulator |

### What each kind of terminal does

A dash means it is missing.

| | Mac 0.2.1, SwiftTerm | Mac 0.3.0, Ghostty | Linux VTE tab | Linux Ghostty tab | Linux lasting shell |
|---|---|---|---|---|---|
| Works offline, needs no service | Yes | Yes | Yes | Yes | Its own host process, on this computer |
| Keeps running when Kajo closes | — | Only a hosted shell opened with `--attach` | — | — | Yes, until a restart; logging out may end it |
| Earlier output | Yes | Yes, in place; for a hosted shell in a sheet | Yes | Yes | Yes |
| Select words and lines, and through output elsewhere | Yes | Yes | Yes | Yes | Yes |
| Select more than one screen | Yes | Yes, but not in a hosted shell | Yes | Yes | Yes |
| Find | Yes | Yes | Yes | Yes | Yes |
| Scroll bar | Yes | Yes, but not in a hosted shell | — | Yes | Yes |
| After the shell ends, in a tab that stays: scroll, search, select, copy | Yes | Yes, but a hosted shell keeps only its last screen | Yes | Yes | Only its last screen |
| Open a web address | — | Yes, but not in a hosted shell | — | Yes | — |
| Mouse in programs | Yes | Yes | Yes | Yes | Yes |
| Option or Alt as Meta | Yes | Yes, except where Option types an ASCII character | Yes | Yes | Yes |
| Font, theme, text zoom | Yes | Yes | Yes | Yes | Yes |
| Tells programs that ask the theme's text, ground and cursor | Not tested | Yes, but not in a hosted shell | Not tested | Yes | — |
| Cursor shape, from the settings and from programs | Yes | Yes; a hosted shell from the settings only | Yes | Yes | Yes |
| Cursor blinks, unless a program wants it steady | Only with the System cursor (#157) | Yes; a hosted shell always blinks | Yes | Yes | Yes |
| Line spacing and history size from the settings | Yes | Yes, but a host decides how much history it keeps | Yes | Yes | Yes, but at most 60,000 lines, and as they were when the shell started |
| Commands on selected text | Yes | Yes, but not in a hosted shell | Yes | Yes | Not tested |
| Splits of the same kind | Yes | Yes | Yes | Yes | —, adds a shell of the usual kind |
| Reopened with a saved workspace | Yes | Yes | Yes | Yes | As a shell of the usual kind |
| Follows directory and title | Yes | Yes, but not in a hosted shell | Yes | Yes | The title |
| The bell marks the tab | Yes | Yes, but not in a hosted shell | Yes | Yes | Yes |
| Screen reader | SwiftTerm's | Text and ranges, by probe only | VTE's | Text, words, lines, caret, selection and what changed, by a test only | Not tested |
| Agent panes | Yes | Yes | Yes | Yes | — |
| Shift+Return and other keys that programs can ask for | Yes | Yes, but not in a hosted shell | Not checked | Yes, but not Ctrl with a digit | As in a Ghostty tab |
| In a package | Yes | Yes | Yes | Only in an archive made with `KAJO_ENGINE=ghostty` | The same |

Kajo turned Ghostty's images off. A direct Ghostty pane supports the
[Kitty keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/) for a
program that switches it on, as Claude Code and Codex do: Shift+Return is a key of its
own, and releases and repeats are told. Hosted shells on the Mac do not support it yet. On
Linux a key that has no bytes of its own, such as Ctrl with a digit, still goes to
the window and its shortcuts.

In a Mac Ghostty pane, Option with a letter sends Escape and the letter, and Option with
Left or Right goes back or forward by a word. A keyboard layout that needs Option for
an ASCII character, such as `[` or the dead `~` on a German one, types that character.
Other characters that Option makes, such as `ß` or the accents on a US layout, cannot be
typed that way. In a direct shell, Page Up and Page Down scroll at the prompt and while a
program only prints, and go to a program that reads keys. A program that asks for
bracketed paste but leaves the whole screen alone, such as a language's prompt, scrolls
like a shell. Over ssh they go to the other
computer while a command runs there. In a hosted shell they always go to the program.
Shift with either scrolls a direct shell every time.

### Measured against today's engine

The [limits](performance/README.md#rules-for-the-next-comparison) were set before the
runs. Linux was timed at `6480dbc` in the VM. The Mac apps come from commit `6d0ab32`, and from `5318a18` with the new probe for
tabs and splits, on an M4 Pro with visible windows that someone was also using. Medians, and 95th percentiles where there are two numbers:

| | Today | Ghostty | Limit | |
|---|---:|---:|---|---|
| Mac, start to first output, two rounds of 20 ([launches](performance/mac-engines-launch.raw)) | 170.8 · 207.1, 175.8 · 199.1 ms | 168.7 · 206.3, 171.9 · 195.0 ms | 10 ms more | Within it, but see below |
| Mac, first start of a new copy, two rounds of 20 ([first starts](performance/README.md#a-first-start-in-both-engines)) | 347.0 · 364.5, 346.4 · 368.0 ms | 401.2 · 411.3, 403.3 · 416.5 ms | None set | **55 ms later** |
| Mac, taking in 1,040 KiB, two runs of five launches, taking turns ([summary](performance/mac-engines-work.raw)) | 5.9, 5.3 ms | 12.6, 6.0 ms | None set | Slower in both runs; ranges overlap |
| Mac, app memory when idle, same runs | 156, 156 MiB | 48, 48 MiB | None set | A third |
| Mac, app memory after that output | 166, 166 MiB | 181, 187 MiB | None set | **A bit more** |
| Mac, another tab, p50 in four runs ([tabs and splits](performance/README.md#tabs-and-splits-in-both-engines)) | 11.9 to 13.4 ms | 8.3 to 8.7 ms | None set | Sooner, but see below |
| Mac, a new split's first output, same runs | 25.3 to 26.6 ms | 36.8 to 38.7 ms | None set | **Later**, but see below |
| Mac, a search in the history beside a busy pane, p50 in four runs ([commands](performance/README.md#commands-beside-a-busy-pane-and-a-slow-plugin)), at `7cba555` | 3.1 to 4.7 ms | 6.0 to 7.2 ms | None set | **Later** by about 3 ms. The palette takes 13 to 14 ms in both, the other pane 1 ms. A plugin that does not answer adds nothing in Ghostty that these runs show |
| Linux arm64 VM, echo of a key, X11 without a GPU, two runs ([#94](persistent-v0/validation.md#a-ghostty-tab-beside-a-vte-tab-on-linux-94)) | 18.4 · 24.1, 18.4 · 26.0 ms | 4.1 · 7.1, 5.5 · 11.0 ms | 2 ms more | Passes |
| Linux x86_64 PC, the same, GTK's own renderer, three runs, **before #207** (#203) | 19.3 · 23.4, 19.1 · 23.1, 19.0 · 22.7 ms | 21.0 · 30.3, 20.4 · 24.5, 20.4 · 24.7 ms | 2 ms more | **Does not pass**: the 95th percentile is 6.9 and 2.1 ms more in two of three runs. Not timed since |
| Linux x86_64 PC, one typed letter, GNOME's compositor without a screen, two runs (#207) | 18.3 · 24.9, 17.3 · 25.7 ms | 3.7 · 4.3, 3.8 · 4.4 ms | 3 ms more | Passes |

On the Mac, the clocks of the start, the tab and the split stop at different moments.
SwiftTerm's stops at the first finished frame after the shell's first output, which may
still be blank or, in a split, be the other pane's; Ghostty's only at a frame with text. So the comparison is harder on
Ghostty.

On 18 December the Ghostty build still took 72 to 77 ms to take in that output
([#151](https://github.com/yairfalse/kajo/pull/151)). Why its memory grows by about 135 MiB
is not known.

On that PC Ghostty had no lead at first: the shell's answer came just after GTK had drawn,
and waited for the next frame. Since #207 a tab waits up to 3 ms for it. In the VM that
changed the median little: 4.6 and 5.5 ms without it, in runs that took turns.

A lasting shell takes longer to open than a direct one, about 44 ms on the Mac and 14 ms in
the VM, and 2 to 3 ms longer to echo
([timings](performance/README.md#direct-and-lasting-shells-on-the-mac-and-in-a-linux-vm)).

Not compared: Linux during a flood, Wayland on arm64, and memory on Linux.
None of the times reach the screen or start at a physical key.

### The three journeys of #89

1. **Local shell and commands: shown on both desktops, by probes.** Describe, bind,
   rebind and reset a command, a refused collision, Git Graph after changing worktrees,
   Escape back to the shell, and inspecting a selected commit (#190, #196), also from a
   Linux Ghostty tab (#209). No person has
   walked through it in one go.
2. **Native instruments: shown on both.** JSON, Return and Git Graph open
   beside a live shell and keep its focus. A slow and a failing plugin leave a
   half-written line alone (#190, #196). So does published JSON (#198, #208).
   On the Mac they also leave the keyboard in Find (#199).
3. **Leaving the desk: not accepted.** A shell keeps its process and private state across
   detaching and reattaching, on both desktops. In separate runs, four quiet hosts ran for
   75 minutes and three flooded ones for one minute
   ([#104](persistent-v0/validation.md#three-busy-owners-one-stalled-observer-each-104)).
   The phone keeps an unsent draft while it is disconnected, in a simulator on the same
   Mac. A real phone, a second machine, locking and changing networks are all untried.

### Installing, failing and going back

The Mac's Ghostty archive ran without a developer library on 19 December: 58 desktop
and terminal checks, against 20 for the SwiftTerm package. A missing or wrong engine
stops the build. The pinned library
[rebuilds from source](persistent-v0/validation.md#rebuilt-from-source) with the same
content on macOS and on Linux arm64. On x86_64 it is not rebuilt, but the
ready-made one gives the same replay (#201). [Going back](install.md#ghostty-desktop-build)
means opening the other build: settings and workspaces are shared, live shells do not move.

The Linux archive with the engine was tried on
28 December in a new Ubuntu 24.04 arm64 VM with GTK 4 and VTE from its packages, and no
compiler or engine library. Extracted under `~/.local` it found its own engine, ran a shell
and showed published JSON. Without the library, or with a file that is none, the app does not
start and says so in a terminal. Going back to the VTE archive and to Ghostty again worked. Both
read the same settings file, and a lasting shell ran on through both changes. The VM had a private X11 display
and no person; saved workspaces and x86_64 were not part of it
([steps](https://github.com/yairfalse/kajo/issues/106#issuecomment-8151637676)).

## Ghostty desktop on macOS

This is the default build. On Apple silicon, provision the pinned static VT archive per the
[qualification notes](persistent-v0/validation.md#qualification-and-rollback).
Then build the full desktop with the normal commands:

```sh
make build
make run
make test-desktop test-terminal
make package
```

`make KAJO_ENGINE=swiftterm build` builds the SwiftTerm app instead, without the
VT archive. The Ghostty app is
`.build/ghostty/Kajo.app`; its sibling `.build/ghostty/kajo` handles
`open`, publications and terminal commands. Quit other instances of Kajo
before switching builds: two windows must not serve the same profile.
The signed bundle includes both native instruments, the host and a private
copy of the CLI named `kajo-cli` so host operations never launch the GUI.
Local shells run in-process without starting a service. The standalone
CLI still builds with `make cli` without any VT library.

The desktop probes exercise Git Graph, Return, JSON, plugin shortcuts,
workspace restore, Find and theme changes on the mounted Ghostty pane.
The low-level SwiftTerm renderer and typing probes remain reference-only.
The launch probe requires the mounted direct Ghostty pane in this build.
It waits for a successful draw of a nonblank shell row, not the initial
empty grid. See [launch measurements](performance/README.md) for limits.
Use [the install and rollback instructions](install.md#ghostty-desktop-build)
for the archive. Check the limits below before switching.

### Opt-in AppKit pane (#100)

On macOS, provision the pinned static VT archive as in
[the host qualification notes](persistent-v0/validation.md). In a trusted checkout:

```sh
make mac-pane
.build/kajo-mac-pane
# Alternatively, explicitly take control of one same-machine hosted shell:
.build/kajo-mac-pane --attach HANDLE
```

This is a development executable, not an installed app. Keep the matching
`.build/kajo-host` beside it. The plain invocation starts a **direct** shell:
Kajo spawns the child and owns the PTY and Ghostty VT state in-process. No
helper, SSH, Ghostty.app or running service is required for that shell.
Closing its pane closes the PTY. With `--attach`, only the first pane attaches
to the existing execution; subsequent shells are direct. The relay uses the
existing control lease. Closing that view detaches, not Stop. Reopen with
the same handle to attach again. Don't replay input after an uncertain loss.
Use `make KAJO_ENGINE=swiftterm build` for the independent reference app.

At the SwiftTerm pin in Package.swift, the public Mac view owns a terminal
and its render loop. The redraw methods draw that state; they do not accept
an external Kajo grid. Feeding it terminal bytes would introduce a second
emulator. The opt-in pane instead applies checked ScreenFrame changes to
the existing Core Text painter. AppKit owns marked text, selection, find,
the clipboard and accessibility. An execution worker owns each direct
engine; a hosted pane consumes a validated replica. Input wakes a blocking
worker, not a per-frame timer. The worker bounds queued input and hands
off one frame at a time; it never schedules a scroll's worth of redraws.

**Links.** Hold Command on a Mac, or Control on Linux, with the pointer on a web address in
a direct shell. The address is underlined, and a corner of the pane tells where it leads. A
click opens it in the browser. This works for an address in the text, also one that wraps or
is partly out of view, and for text that a program made a link (OSC 8). Output can be written
to deceive, so the corner always tells the real address, and a click opens only the one it
told: not another that came there since. Nothing opens without the click. Only `http` and
`https` addresses count, and only if the site can be read off them. So there is no link if

- the site's name is not in ASCII, or a character that is neither ASCII, a space nor a drawn
  line follows right after it, as in `https://a.example。b`;
- the site is a number in another form than usual, such as `0177.0.0.1` for `127.0.0.1`;
- a user name comes before the site;
- `…` cuts the address short, or it runs into text with a link of its own.

If the pane is too narrow for the address, the corner leaves out the beginning of a long site
name, not its end, which says whose site it is. While it is held over a link, the click is
Kajo's, also in a program that follows the mouse.

On Linux the same click opens a file, a folder or a commit that the output names, in a direct
shell with Ghostty's engine. Kajo looks for it from the folder that the shell is in. A name can
have a line after it, as in `src/main.rs:12:5`, and `~/`, Git's `a/` and `b/`, and `file:` links
of this computer work too. A commit is 7 to 64 hexadecimal digits that the repository there has.
Only what exists is underlined, and the corner tells its full path, with symbolic links followed,
or the commit and its repository. Text and commits open beside the terminal, a folder opens
in the file manager, and any other file is shown there in its folder. No file is run, or opened
by another program. Nothing is looked up while `ssh`, a container tool or another program that
shows a different computer is in front: a name there is not a file here.

**Scrollback.** Scroll up in a direct shell, or press Shift with Page Up, Page
Down, Home or End. The view moves by parts of a row and holds still under new
output; a key that reaches the program goes back to the running screen. A
program that follows the mouse gets the wheel, and another full-screen program
gets arrow keys. Shift, or looking at earlier output, keeps the mouse for the
pane. Double-click selects a word and triple-click a line, through soft wraps. A
selection lasts until its own rows change. In a direct shell it stays with its
text when the view scrolls or the window gets another width: drag past the top
or bottom edge to select more than one screen, and Copy takes all of it.
All of this works on after a direct shell or an agent has ended, until its pane closes.
A scroll bar shows over the right edge when the view moves or the pointer is there. It
hides a second later, or once the view is back at the end if macOS always shows scroll
bars.

**Cursor.** It blinks once it has been still for half a second, unless a program asks for
a steady one, Reduce Motion is on or the view stands between two rows. Core Animation shows and hides a picture of the cell
without the cursor over it, so a blink wakes nothing in Kajo and draws no frame. In a
hosted shell it always blinks: the host does not say yet what a program asks for.

A hosted shell's output is with its host: scrolling up or Shift–Page Up opens
Terminal History, a sheet of text. ⌘F in a direct shell searches all the output kept,
from the newest match, moves the view to it and says which it is, such as "3 of 120";
letters match in either case. In a hosted shell it starts on the grid in view, and a
miss opens the sheet with the match. Press Return there to look for the next one. The rest
of this part is about the sheet. Search is literal and case-sensitive, newest first. Older
and Newer browse pages. Select text to copy, then close to return to the
running shell. A match can continue onto the next page or the same-cut
live screen; only text on the displayed page is selected. Opening history
does not take control or resize the terminal. Older hosts without this
capability keep live Find and pass Shift–Page Up to the program.

History is text, not a second terminal or a recording. The owner retains
at least the number of lines in Terminal Settings, and at most one engine page more
(48,000 cells: 600 rows of 80 columns). A host does the same for a
lasting tab, where a larger number than 60,000 counts as 60,000, and keeps up to 512 KiB for
other shells unless `--lines` says how many.
The current screen and evicted rows are not part of it.
Reading keeps the displayed page and selection still as output arrives.
If the next page would come from a different sequence, use Refresh to
start again. An expired or unavailable search is not a negative result.
History requires a live pane and, for an attachment, a compatible owner
and relay. It is not saved with the workspace.

On the live grid, a Find match stays on its cells across unrelated row
updates. A change to a matched row, its run of identical rows, scrollback
depth, grid size or active screen clears it. Find tracks visible cells,
not the identity of log entries that look identical after a redraw.
Copy joins soft-wrapped rows but
keeps explicit line breaks. Use an execution created with this build. Older
owners lack wrap information, so attachments across that boundary are refused.
Keep the matching older client for existing executions. Shift at mouse-down selects locally
until release, even if Shift changes. Paste is terminal input (newlines may
run commands), text only, at most 16 MiB in a direct shell and 8,186 UTF-8
bytes in a hosted one, with a space for each control character. A shell has at most
512 columns and 256 rows; the Mac app asks a hosted one for no more than 160 × 60. The direct engine reports focus and
provides OSC 22 shapes (unmapped shapes use a visible I-beam); the hosted
profile does not carry pointer shape or focus reporting. A hosted pane
has no local child PID or child directory. This slice does not provide
remote path mapping, rich keyboard protocols in a hosted pane
or lasting agent panes.

A program that switches on the Kitty keyboard protocol gets each key as the engine
encodes it when it is written. Not covered: modifier keys pressed alone, and xterm's older
`modifyOtherKeys`. Any other program gets xterm's bytes, with Return for Shift+Return, and
F1 to F12. Ctrl with a letter that is not Latin counts as the Latin letter on that key.

Run `make test-mac-pane` with the window visible, zsh, Vim, less and fzf on
PATH. It runs the SwiftTerm reference and native probes separately, without
changing the general clipboard. The hosted probe creates and stops its own
disposable execution. The [Mac typing measurements](performance/mac-pane-echo.md)
explain the two frame endpoints. The [mixed workload probe](performance/mac-mixed.md)
adds a flooding split and repeated JSON inspection. The [fixed-output CPU
probe](performance/mac-cpu.md) measures a million lines through the final draw.
The [same-pane probe](performance/mac-flood-echo.md) follows each input through
the foreground program to its drawn echo while that program floods the pane.
The [drawing breakdown](performance/mac-draw.md) separates the time before
AppKit starts drawing from the painter call. The [handoff measurements](performance/mac-draw.md#when-the-worker-is-waiting-for-its-own-view)
show how queued input and near-due frames affect echo latency.
The [deadline probe](performance/mac-deadline.md) targets the last part
of a flood interval to reproduce slow echoes more frequently.
The [Mac main-queue comparison](performance/mac-main.md) measures how
painting short flood rows together affects input latency and CPU time.
The [slow-reader probe](performance/mac-reader.md) separates input waiting
on the PTY from the wait for a follow-up draw.
The [backlog probe](performance/mac-backlog.md) keeps output flowing
while a key waits to be read.
Run `make test-desktop test-terminal`
separately to check the shipping app.

## Ghostty desktop on Linux

This is the default build on arm64 and x86_64. Provision the pinned library,
`libghostty-vt.so`, per the
[qualification notes](persistent-v0/validation.md#qualification-and-rollback), in
`.build/persistent-vt` or in a folder that `KAJO_VT_LIB_DIR` names. The qualified
files come with each release from 0.3.0 on, as `libghostty-vt-linux-aarch64.tar.gz` and
`libghostty-vt-linux-x86_64.tar.gz`; the build refuses any other, also one built from the
same source. Without them, or while the [releases page](https://github.com/yairfalse/kajo/releases)
still ends at 0.2.1, use `make KAJO_ENGINE=vte build`. With them, the normal commands
build the app:

```sh
make build
make run
make install PREFIX="$HOME/.local"
```

`make KAJO_ENGINE=vte build` builds the VTE app instead, without that library. The two do
not mix in one place: `make install` refuses to put VTE over the engine's files. The
app, its command line and `kajo-host` are in `.build/ghostty-linux`, with the library
beside them. Installed, the library is in `lib/kajo` and nothing else uses it.
`make package` puts the library in the archive too; the VTE archive's name ends in `-vte`.
`make run-ghostty` runs the app with a profile of its own
under `.build/ghostty-linux`, to try it beside the one you use.

Every new pane is a Ghostty one: a first shell, a split, a pane of a saved workspace and
an agent. **New VTE Shell** opens one of the older kind.

A Ghostty tab follows its shell's directory, title and exit, and the app's
shortcuts work from it, as do commands that act on selected text. Lines and
blocks fill their cells, so borders have no gaps in any font. It uses
the font, spacing, colors and cursor shape from Terminal Settings, and text zoom
works as in other tabs. The cursor blinks as the desktop's settings say, unless a
program asks for a steady one. In a lasting tab it always follows the settings: its host
does not say what a program asks for. Grids can grow to 512 × 256 cells.

A typed letter is usually drawn at once. GTK runs its frame clock right after
each key and then not again for a whole refresh, so an answer that comes 2 ms
later would wait up to 25 ms. A Ghostty tab therefore holds the window for up to
3 ms after a key, until there is news from the program. That is usually the
letter. A slower answer, or one that other news came before, is drawn as before.
Lasting tabs do not wait.

The wheel, a touchpad and Shift with Page Up, Page Down, Home or End move
through earlier output, in its colors. **Terminal Settings** sets how many
lines to keep, as for VTE shells, and a change reaches open tabs at once, but not a
lasting tab: that keeps the number it started with.
Ghostty drops old lines in blocks, so the number is not exact. The standalone
pane keeps 512 KiB.

In a program that follows the mouse, such as `vim` with `mouse=a`, clicks,
drags and the wheel go to the program. Hold Shift to select text or scroll
instead. In a full-screen program that does not, such as `less`, the wheel
sends arrow keys. A lasting tab does not do either yet: there the wheel only scrolls.

A scroll bar comes up over the right edge when the view moves or the pointer goes
there, and leaves a second later. Without overlay scrolling in the desktop's settings
it stays until the view is back at the end. At the end, a program that follows the
mouse keeps the edge to itself.

After the shell or agent in it has ended, a direct pane can still be scrolled, searched
and copied, until it closes.

**Find in Terminal** searches the screen and all earlier output, from the newest
match, and says which one shows and how many it found. It takes the text as it
is; only ASCII letters match in either case. A match can cross a soft wrap. The
highlight stays on its words while you scroll. A plus after the number means
there may be older matches that it has not looked for yet.

The view glides: it follows fingers on a touchpad and rolls on after a flick,
and the wheel and the page keys end on a whole row. With animations turned off
in the desktop settings, it moves at once. New output leaves the view where it
is, and typing returns to the running screen. Once the limit is reached, new
output drops the oldest rows, also under a view that shows them.
Full-screen programs keep no earlier output.

### Lasting shells in the Linux app

The Ghostty build also has **New Lasting Shell**. Its program keeps running
when you close the tab or Kajo, and when Kajo crashes. **Open Lasting Shell**
lists the ones still there and opens one with its screen as it is now. Kajo
says when it starts if any are waiting. Closing Kajo does not ask about them,
because it does not end them. To end one, exit its shell: its tab closes, and Kajo
clears the rest away. `kajo terminal stop HANDLE` ends one from outside. One that
ended while no tab showed it is still in the list, to read its last screen. A tab whose
shell ends within two seconds of opening it stays for the same reason.

`kajo-host` beside the app owns these shells, one process each, in the same
catalogue as `kajo terminal`: every profile sees the same list. They do not
survive a restart of the computer, and logging out may end them. One window
or device controls a shell at a time. Where another one has control, the tab
shows the screen and says so. Press Enter twice to take control; the shell then
has the size of this tab again. Those two are not typed, nor is anything that
was still on its way when control was lost. One Enter takes nothing, however
long it is held, and neither does a line typed by mistake. The phone app has a
button for the same. A shell that an older Kajo started can only be taken over once
the other device has let go of it.

A lasting tab scrolls, searches, selects and copies like any other, also while
another window or device has control. Its place in the output is its own: nobody else's
screen moves. That place waits behind a full-screen program, as in any tab. It keeps the number
of lines that Terminal Settings had when it started, at most 60,000, and after its shell ends
only the last screen. A shell that an older Kajo started shows its running screen only.

A lasting tab is as large as its window, up to 512 × 256 like any other. In a shell that an
older Kajo started it stays at 160 × 60. An older Kajo, on a phone or a computer, cannot show
more than that, and says so when somebody makes the window larger: who watches does not decide
the size. The phone app paints a very large screen a little more coarsely, to save memory.

A lasting tab has the name of the folder it started in until a program sets a title, and a
bell marks it, like any other tab. Its cursor looks as the program asks. All three also while
another window or device has control. A bell from before the tab was opened does not count.
On Linux a new tab starts in the
folder where its shell is then, and Git Graph and saved workspaces find it there. Return keeps
it under the workspace it started in, as it does with any tab.

Its shell is the one from Terminal Settings, with the environment that Kajo has when the tab
is made, so the SSH agent, the display and the session bus work in it as in any other tab. It
keeps that environment for as long as it runs: after a new login its SSH agent can be gone. What
SSH and the better known terminals say of themselves is left out, and so are the variables that
you name in Terminal Settings. The tokens of a tab are left out too:
`kajo attention` and `kajo review` do not work in it. A saved workspace reopens it as a shell of the usual kind.

A program in it gets the mouse, the wheel and whole keys such as Shift+Return as it asks for
them, from whoever has control. In a tab that only watches, the mouse selects and scrolls and
the program hears nothing. A program that does not read for a while misses how the mouse moved
and the wheel turned, and nothing else. In a shell that an older Kajo started the mouse stays
with the tab, Shift+Return is Return, and a new tab from it starts in the folder that shell
started in.

`rust/lasting.rs` starts, lists and forgets lasting shells for either desktop.
The macOS app does not use it yet.

## Standalone GTK pane (experimental, Linux arm64)

The [GTK prototype](../Experiments/PersistentTerminal/gtk-pane/src/standalone.rs)
uses the same direct shell and hosted attachment code as the Mac pane.
A worker sends complete screens
with shared unchanged rows. GTK draws Pango glyphs at host cell positions,
never through VTE. This is a separate executable, not the desktop deck.
Build only with the [qualified library](persistent-v0/validation.md#reproduce)
and development files of GTK 4.14 or later. From the repository root, with
`KAJO_VT_LIB_DIR` set to the absolute library directory:

```sh
export CARGO_TARGET_DIR="$PWD/.build/gtk-candidate"
cargo build --locked --manifest-path Experiments/PersistentTerminal/gtk-pane/Cargo.toml
cargo build --locked --manifest-path Experiments/PersistentTerminal/Cargo.toml --bin kajo-host
runtime=$(mktemp -d "$CARGO_TARGET_DIR/runtime.XXXXXXXX") &&
cp "$KAJO_VT_LIB_DIR/libghostty-vt.so" "$runtime/libghostty-vt.so.1" &&
echo "549e7781f81375a07ba811a78b472a82bd7f339464aead165da13077017e286e  $runtime/libghostty-vt.so.1" | sha256sum -c - &&
LD_LIBRARY_PATH="$runtime" "$CARGO_TARGET_DIR/debug/kajo-gtk-pane"
```

The pinned ELF object requests the SONAME with **.1** at runtime. Merely
linking the verified build input did not satisfy that dependency on the VM.
Cargo tests now get a copy of the exact verified link input under that
name in the host build's private output directory. With no loader override,
`make test-gtk-pane` passed on Linux arm64: build, Clippy and a PTY test
that paused reads for two seconds and checked application-mode Up after
64 KiB of text. The standalone binary outside Cargo still needs the
private runtime above.
Do not install this copy system-wide. The [Linux app](#ghostty-desktop-on-linux) brings its own.

### Optional Wayland frame preview

For the standalone direct shell only, GTK 4.18+ with Wayland and
`wayland-client` development files can build a separate experiment:

```sh
pane=Experiments/PersistentTerminal/gtk-pane/Cargo.toml
cargo build --release --locked --manifest-path "$pane" --features wayland-preview
LD_LIBRARY_PATH="$runtime" "$CARGO_TARGET_DIR/release/kajo-gtk-pane"
```

Use the verified library for the target architecture. Omit the feature
and rebuild to return to normal GTK drawing. The installed desktop and
hosted panes are unchanged.

After a key in a quiet pane, the worker's next complete screen can be
shown on an input-transparent Wayland child while GTK waits for its
[next frame](performance/gtk-frame-clock.md). It is actual output,
not a prediction or confirmation of the key. GTK removes the child in
the same parent commit that shows the latest screen. If the rows, cursor,
other frame metadata, geometry and font settings still match and no selection is active,
GTK uses the preview image instead of drawing the glyphs twice. If a
complete image misses the preview deadline, GTK can still use it on
the next draw under the same checks. It does not appear early or change
the active cursor or selection before that draw. Partial images are
discarded. Only new output restarts the 20 ms quiet interval.

Within one image the pane can copy a repeated printable ASCII cell
when both colors match. It draws cursor cells, partial cells, wide
characters and combining sequences individually. Continuous output
stays on GTK's clock. For an unselected frame with at least 256 visible
ASCII glyphs, GTK can use the same cell copying on its scheduled draw
without submitting a preview.

Each preview still copies pixels to a shared buffer (up to 8.4 MB).
The pane reuses that buffer only after the compositor releases it.
If it is busy, GTK draws without waiting. The preview also
skips stale, contended or replaced frames, active selections, changing geometry,
non-unit scaling and surfaces over 2.1 million pixels. Its 4 ms paint
budget is cooperative, not a hard bound on a glyph or system call.

`make test-gtk-pane` also checks the feature when the development files
are available. The additional ignored test reads pixels and clicks in
the compositor. **Only** inside a disposable private Sway session with
one borderless tiled window at scale 1, `grim` and `swaymsg`, run:

```sh
KAJO_PRIVATE_SWAY=1 GDK_BACKEND=wayland GSK_RENDERER=cairo \
  cargo test --release --locked --manifest-path "$pane" --features wayland-preview \
  -- --ignored gtk_wayland_preview
```

### Attach to an existing local shell (#101)

With no arguments the pane starts a direct shell. To take control of an
existing Kajo shell, use its full handle from `kajo-host list` in the same
catalogue. Keep the matching `kajo-host` beside the GTK executable. Using
the verified runtime directory from above:

```sh
LD_LIBRARY_PATH="$runtime" "$CARGO_TARGET_DIR/debug/kajo-host" list
LD_LIBRARY_PATH="$runtime" "$CARGO_TARGET_DIR/debug/kajo-gtk-pane" --attach "$handle"
```

Wait for **Hosted** before typing. The pane saves window geometry while
connecting, not keystrokes. A bad handle or busy controller fails without
starting a replacement shell. Close the window or press Ctrl+Shift+D to
detach; the host keeps the process alive. After a confirmed exit, **Hosted
— Ended** keeps the final screen read-only until closed. A lost connection
reports an error instead. Input is never retried automatically. If the
host refuses a write, the local pane relay discards later queued input,
including Return. The pane becomes **Read-only** and keeps showing output
until exit or detach. Reattach and check the line before continuing.

On arm64 Xvfb a second controller was refused. The first kept control
past the five-second lease, then detached with zero clients and no active
controller. Reopening recovered the same shell PID and unexported variable.
Resizing to 900 × 512 gave `stty size` of 26 × 90. Both exit while attached
and reopening after exit showed **Ended**.

### Text styles and cursor (#101)

The pane draws bold, italic, faint, inverse, concealed, struck and
overlined text, and single, double, curly, dotted and dashed underlines.
Every glyph stays in its host cell, so an italic that
leans past the edge is clipped. Blinking text is steady and an underline
uses the text color.

The cursor is a solid block when typing reaches the shell, and an outline
when the pane is unfocused, connecting, read-only or ended. A bar or an
underline looks the same in all of these. A program
in a direct shell can ask for a bar, an underline or a block (DECSCUSR), and
give the choice back to the settings. A host does not pass that on yet.

### Full-screen painting (#101)

Each draw lays out a character once per style and reuses it. Neighbouring
glyphs in one font and color are shown in one Pango call, spaced by the host's
grid. A glyph whose ink leaves its cell, or a character made of several
glyphs, is still clipped and drawn alone.

Median of 60 draws into an image, release build, Fedora 45 on x86_64,
Cairo, two runs each on 2026-12-22 with other light work on the machine:

| Screen, 120 × 40 | Before | After |
| --- | ---: | ---: |
| 4,800 letters | 65–71 ms | 5.0–5.2 ms |
| 80 letters | 1.4–1.8 ms | 1.4 ms |

This is drawing time only, not the time from a key to the display. Pictures
before and after were identical at scale 1 and 2. At scale 1.25 and 1.5 up to
0.3% of color values differed, only with cell sizes that do not land on whole
screen pixels: letters that fit are no longer softened by the clip there.

### Selection and clipboard

Double-click selects a word and triple-click selects a line, through soft
wraps.

Drag across visible cells to highlight text and copy it to the Linux
primary selection. Middle-click pastes that selection. **Ctrl+Shift+C**
copies the highlight to the regular clipboard; **Ctrl+Shift+V** pastes
from it. A right click opens a menu with both; in a program that follows the
mouse, hold Shift. Plain Ctrl+C still goes to the terminal. Copy works on a
read-only or ended hosted pane, but paste requires a writable shell.

Hold the button above or below the pane to scroll and select more than one screen. The selection stays with its text when the view
scrolls, output pushes it up or the window gets another width, and both
clipboards get all of it.

Copy keeps wide and combined characters together, joins soft wraps,
keeps explicit line breaks and omits concealed text. Changing the selected
rows or the active screen clears the highlight. In a shell that an older Kajo hosts, so
does another grid size or history depth.
The primary selection keeps the text from the last completed selection.

Paste accepts up to 16 MiB of UTF-8 text in a local shell, and 8,186 bytes in
a hosted one. A control character in it (other than newline, return and tab)
becomes a space, so it cannot act as a key or end the paste early, and a line
break from Windows becomes one newline. Newlines can
execute commands. The terminal owner applies bracketed paste when the
application requests it. Without that, a local shell gets Return for each
newline, as if the lines were typed. A failed, oversized or non-text paste pauses input and
discards later queued keystrokes, including Return. Check the line before
resuming with Ctrl+Shift+R. Pasting from an empty clipboard does nothing.

### Input and direct-shell exit

The pane batches adjacent text in chunks of up to 8 KiB, without moving
it past keys or resizes. If a keystroke cannot fit in the 32 queued slots,
input pauses, including Return. Check the incomplete line, then use Resume
or Ctrl+Shift+R to continue; rejected keys are never replayed. A shell
leader exiting stops writes, not the drain of its descendants' PTY output.

Keys use xterm's encoding: cursor keys, Home, End, Insert, Delete, Page Up,
Page Down and F1–F12, with Shift, Alt and Ctrl. Alt with a character sends
Escape first. Cursor keys, Home and End without modifiers follow the mode the
program asked for. Shift with Home, End, Page Up, Page Down or Insert is not
sent, because VTE scrolls or pastes with them. A direct pane scrolls too;
pasting with Shift+Insert is still missing. A program can ask
for whole keys with the Kitty protocol. Then Shift+Return, for example, is not
Return, and text that takes several keys arrives as text.

On arm64 Xvfb, `wc -c` received 257 bytes (256 characters and Return)
both paced and in a burst. After 200 rapid cursor keys, Return stayed
blocked past queue drain until explicit resume. Resizing after the shell
exited no longer cut short a child writing after three seconds: both runs
exited successfully after the child finished.

### Idle and busy direct GTK panes (#101)

The worker waits for PTY activity and viewer input on the same thread.
One socket byte signals an input queue becoming nonempty, and one in the
other direction signals a complete frame. Until GTK draws, the owner can
replace that frame without another notification. In a quiet shell the
worker still checks for leader exit every 500 ms: a silent descendant can
hold the PTY open. A pending reply keeps its own retry interval. A blocked
write waits for PTY space or output, not the next key, and viewer close
interrupts that wait.

On the arm64 Linux VM, the same debug build recipe and private Xvfb display
setup with interactive `/bin/sh` gave these idle samples. Focus the window,
wait one second, then at 0, 4 and 8 seconds sum `voluntary_ctxt_switches`
across the pane's `/proc/PID/task/*/status` and read fields 14 + 15 of
`/proc/PID/stat` (100 ticks/s). The child shell is not included.

| Eight seconds at a prompt | Voluntary context switches | Process CPU ticks |
|---|---:|---:|
| c2d0cac, 5 ms worker and 10 ms GTK timers | 1,991 | 20 |
| Readiness and frame notifications | 16 | No tick change observed |

These are short VM samples, not a power measurement, proof of zero CPU
use, a VTE comparison or a physical latency result. The GTK tests cover
idle wake, cursor mode changes before queued keys, notification coalescing,
close under backpressure, deferred resize and draining through EOF.
The additional graphical test forces the last frame and EOF to arrive
before GTK dispatches either. It checks that a visible area paints the
last text and that an unmapped area exits after its bounded grace period.
The clipboard test starts its own Xvfb display and requires the X11 backend
before writing to either clipboard. It checks independent selection ownership,
Unicode, the paste limit, and drag, shortcut and middle-click input using
`xdotool`:

```sh
GDK_BACKEND=x11 xvfb-run -a cargo test --locked --manifest-path Experiments/PersistentTerminal/gtk-pane/Cargo.toml -- --ignored gtk_draws
cargo test --locked --manifest-path Experiments/PersistentTerminal/gtk-pane/Cargo.toml -- --ignored gtk_private_clipboards
cargo test --locked --manifest-path Experiments/PersistentTerminal/gtk-pane/Cargo.toml -- --ignored gtk_screen_reader
```

The last one is a screen reader's side of the accessibility bus. It starts a display and a
bus of its own (`xvfb-run`, `dbus-run-session`, `at-spi2-core`), finds the terminal and reads
text, words, lines, the caret and the selection. It hears each letter as it is echoed, and
only the new lines when output moves all the others up. Nobody has listened to Orca read a
Ghostty pane yet.

On the arm64 VM, a private Xvfb display and xdotool drove a real /bin/sh:
type a marker, resize to 900 × 512 pixels, run `stty size` (26 × 90),
exit. Build and Clippy passed. This checks X11 input and resize, not visual
fidelity, Wayland, physical latency or AT-SPI (the accessibility bus was
missing). The prototype supports direct shells and local hosted attachments,
text styles, editing and function keys, and IM commit. Search, application mouse reporting,
preedit, accessibility and workbench integration still need qualification.

## Terminal settings

Open **Terminal Settings** in the palette. See [configuration](configuration.md)
for defaults, the editable file, and the macOS renderer override.

See [keyboard shortcuts](shortcuts.md) for terminal controls and bindings.

## Shells and layouts

Kajo opens a local shell immediately. Tabs and panes are independent PTYs;
closing one pane does not close its sibling. Closing the app ends its local
terminal sessions. It does not detach jobs, and opening a folder again
does not replay earlier commands or restore scrollback. Use a multiplexer
such as tmux when you need a session to survive the terminal app.

Start the shared desktop from your app launcher or an ordinary shell.
If Kajo detects an agent session marker such as `CLAUDECODE` at startup,
it stops before opening a shell. Otherwise every tab could inherit the
marker and tools could mistake your own commands for an agent’s. Starting
agents **inside** a running desktop is fine; they can still publish results.
An explicitly isolated [profile](configuration.md) keeps its markers.

If an older instance already inherited a marker, a new tab in that instance
won’t help. Use a separate terminal opened from your app launcher for
personal approvals. Finish your jobs before quitting and reopening Kajo.

The directory used for new shells and Git actions can follow the active
local shell. The [Return workspace](return.md) is deliberately more stable:
changing directories in the shell does not move publications or notes
to a different Return history.

At startup Kajo raises its own open-file soft limit to 4096, or to the hard
limit if that is lower, so its local listener keeps serving under load.
Shells started in Kajo inherit that limit: `ulimit -n` shows 4096 where a
macOS login session usually shows 256. Lower it in your shell startup file
if a tool depends on the smaller default.

## Terminal comparison and regression checks

On macOS, run `make compare-terminal` to compare Kajo and an installed Ghostty
(override the executable with `GHOSTTY=/absolute/path/to/ghostty`). It alternates
five fresh launches of each app with isolated configuration and runs the same
child on a real PTY. It reports launch-to-child readiness and a fixed-output
write/drain time, with the median, range and observed grid. The child gives
the window up to a second to reach the requested grid before writing. The corpus includes
alternate-screen switches, true color, combining text, CJK and emoji, followed
by a sustained text stream. A drain marker is **not** proof of rendered pixels
or a measure of key-to-paint latency. Kajo's own `--typing-probe` measures
PTY echo to a rendered frame separately. To compare two native Kajo builds,
run `.build/kajo-tests --compare-kajo BASELINE_EXECUTABLE CANDIDATE_EXECUTABLE`.
The harness also samples idle CPU and the app's physical footprint before
and after output; this is not total child or peak memory.

On Linux, run `make compare-terminal` from a Wayland session with Python 3,
Noto Sans Mono, Ghostty and a compositor that supports `wp_presentation`.
Turn cursor blinking off in the desktop's settings first, on GNOME with
`gsettings set org.gnome.desktop.interface cursor-blink false`: Kajo's
cursor follows that setting, and every blink would add a frame.
The run opens isolated Kajo and Ghostty windows in alternating order. Keep the
comparison windows visible. Both
apps run the same PTY workload with a 13-point font and a steady bar cursor.
The probe reports the median, 95th percentile and maximum time from a PTY
write to the buffer commit observed in the Wayland trace and to compositor
presentation. It uses the compositor's monotonic presentation timestamps.
This measures the output path starting at the PTY, downstream of keyboard
delivery and shell line editing.

On Linux, `make probe-typing` opens a separate Kajo profile on Wayland
and starts your shell through a PTY relay. It requires Python 3.11 or
newer, and cursor blinking turned off as above. Try a short line at the
shell prompt. Use a second run for the
terminal app where you notice rough typing. Exit the probe shell to
display results. The window closes after two minutes if the shell is
still open.

The probe measures Wayland key delivery to PTY input, PTY input to the
first child output, and child output to compositor presentation.
Wayland key timestamps have millisecond resolution. The probe uses a
steady bar cursor and pairs responses only when the PTY input, output
and frame submission occur before the next keypress. Background output
can affect pairing, so start with a quiet shell. The probe retains
timestamps and event counts in memory. It does not save key identities
or terminal text.

`make test-terminal` checks keyboard-driven splitting, resizing and focus on
real PTYs. On Linux it runs on an X11 display of its own; this covers X11, not
Wayland, and verifies Unicode clipboard bytes and bracketed-paste framing.
The Linux terminal probe and the macOS `make test-desktop` probe check Git and
JSON focus. Publication preserves the operator's focus, and dismissing a
result returns to the pane that produced it.
Set `KAJO_TMUX_PROBE=1` for the Linux test to exercise attachment and detachment
against an isolated tmux server (requires `tmux`).
These probes do not substitute for visual Unicode, IME, macOS clipboard,
accessibility, or remote SSH checks.

## Earlier Ghostty companion and embedding experiment

The original companion kept the terminal in the installed Ghostty app and used
AppKit and SwiftUI for the Kajo UI. It preceded the current embedded terminals.

## Machine evidence

- Apple Silicon, macOS 27.0.1, Swift 6.4 from Command Line Tools, Zig 0.17.1, Rust, zsh and tmux available. Atuin was not on `PATH`. No full Xcode was found; `xcodebuild` requires it. Shell startup files were not changed.
- Installed Ghostty 1.4.0 reports Zig 0.17.0, Metal, Core Text and kqueue. `nm` shows `ghostty_app_new`, `ghostty_surface_new` and `ghostty_surface_read_selection` **in a Mach-O executable** (`otool -hv` reports `EXECUTE`). The installed bundle contains no linkable Ghostty framework. Exported executable symbols aren't an embedding contract.
- The local upstream source matches the v1.4.0 annotated tag `ce787fc18a7782e81585beb63f0d905ccaf69284`, commit `83fb95624b0439ee660c2679b43b38c8b63769cd`. The source is MIT-licensed. Its Zig version guard accepts installed 0.17.1. `GhosttyKit.xcframework` packages the full internal app bindings, distinct from the VT-only archive.
- Ghostty documents launching on macOS via `open -na Ghostty.app`. Its installed config exposes `working-directory`, `initial-window`, and `quit-after-last-window-closed`. The companion passed those as separate launch arguments through `NSWorkspace`. The installed Ghostty scripting dictionary exposed terminal identity and working directory, but not selection read. The companion did not scrape Accessibility or read the clipboard automatically.

## Paths considered

| Approach | Decision |
| --- | --- |
| Native host using Ghostty's full surface | First choice for the alpha. A standalone probe type-checks against the pinned headers; linkage and runtime still need the full library. |
| Thin upstream macOS fork | Fallback if embedding is impractical. Requires pinned source, verified dependencies and a reproducible app build. The installed binary is not a forkable build artifact. |
| VT library with new presentation | Deferred. VT parsing alone does not deliver Ghostty's Metal presentation, native input, PTY and shell behavior. |
| Native companion to the installed app | Implemented. Keeps the real engine and normal shell but does not establish terminal ownership, selection capture or attachment in Kajo. |

## Prove one native surface

From the Kajo checkout, with the pinned Ghostty source at `.build/ghostty-src`:

```sh
make ghostty-probe-typecheck
```

This command passed with the exact v1.4.0 headers. The standalone probe creates a native window and hands its view to GhosttyKit. It requires actual zsh output on a PTY, reads a fixed marker back through Ghostty's terminal buffer, then requires the terminal grid to widen when the window resizes. It does not yet test drawing fidelity, interactive input, clipboard, selection, or the operator's shell setup.

To link and run it, use a machine with full Xcode, its Metal Toolchain, the compatible Zig toolchain, and access to upstream's hash-pinned dependencies. From a normal desktop terminal, run from the Kajo checkout:

```sh
(cd .build/ghostty-src && zig build -Demit-macos-app=false -Demit-xcframework=true -Dxcframework-target=native -Doptimize=ReleaseFast --summary failures)
make ghostty-probe
```

The Zig build targets only the library and its resources, leaving the installed app alone. `GHOSTTY_SLICE` can point to the matching macOS slice from a trusted build of the pinned source, and `GHOSTTY_RESOURCES` to that build's `share/ghostty` directory. Don't substitute `ghostty-vt.xcframework` for `GhosttyKit.xcframework`.

The attempted Zig build here stopped at `UnknownHostName` for `deps.files.ghostty.org`, before producing an archive. Separately, the selected Command Line Tools installation cannot run `xcodebuild` or find `metal` or `metallib`, all explicitly invoked by the pinned build. No archive was linked and the full-surface probe has not run. A renderer and compatibility comparison remains open.

Primary references for the next run: [Ghostty source](https://github.com/ghostty-org/ghostty/tree/v1.4.0), [libghostty](https://ghostty.org/docs/libghostty), [Ghostty configuration](https://ghostty.org/docs/config/reference), and [Acme and plumbing](../FOUNDING.md#intellectual-foundations).
