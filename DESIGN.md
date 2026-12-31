# Kajo · Computing as craft

Kajo is an open, extensible terminal workbench. Lead with the shell and the
native instruments that work alongside it; Git and agents are examples,
not prerequisites. Kajo belongs to False Systems, but it has its own
character: exacting, off-centre, and quietly funny. Think of a Bell Labs service
manual that fell into the hands of a Dada typesetter. The geometry does the
explaining; the oddness has one place to land.

## The Speaking Machine

[`kajo-master.png`](assets/branding/kajo-master.png) is the approved transparent
raster original. Preserve its eye, circle, prompt, cursor, beam, paper, and
transparent exterior. Do not trace it, redraw it, recolour it, crop it, or
stretch it. If a small icon needs optical work, propose a separate variant for
review.

## The app icon

The icon is half a face and two shapes: the prompt over a photograph printed in dots
on Sun, beside a Machine circle that rests a little on a Signal square. It has three
drawings. [`kajo-icon.svg`](assets/branding/kajo-icon.svg) is the icon, with the outline
Apple uses. Below 64 px the photograph would blur, so
[`kajo-icon-plain.svg`](assets/branding/kajo-icon-plain.svg) has only the shapes, and
[`kajo-icon-small.svg`](assets/branding/kajo-icon-small.svg) puts their edges on whole
pixels for 16 and 32 px on Linux. Change the drawings, not the PNG files made from
them. The master above stays Kajo's picture, on the social card.

The photograph is of the actor Reuven Bar-Yotam, by Fritz Cohen, 1970, from the National
Photo Collection of Israel. [Wikimedia
Commons](https://commons.wikimedia.org/wiki/File:Reuven_Bar_Yotam,_1970.jpg) lists it as
public domain.

The identity should survive without the logo. Use asymmetrical composition
on a strict left-aligned grid, solid planes, purposeful spacing, and one
unexpected geometric gesture. A cursor block denotes focus or action; a
parallel line denotes a path; a wedge indicates direction. If the geometry
does no work, remove it.

## Colour and type

| Token | Value | Job |
| --- | --- | --- |
| Paper | `#F2E8D5` | Editorial ground |
| Ink | `#171717` | Type, rules, and contrast |
| Signal | `#E83B18` | A deliberate interruption |
| Sun | `#F4C300` | Emphasis and active focus |
| Machine | `#17469E` | Optional accent, usually a data path |
| Neutral | `#A49E91` | Secondary marks and low-priority structure |

Paper and Ink carry the page. Use one strong accent before reaching for
another. Pair accent and neutral marks with words or shapes; never make hue
the only indicator. These editorial tokens do not replace terminal ANSI
colours or the platform's focus and accessibility behaviours.

Use Geist for display and prose and Geist Mono for technical labels, as
the False Systems site does, where those fonts are controlled. Prefer portable system
fallbacks for hosted media and native app controls. Do not ship a font just
to make a panel look like the README. Use a real heading hierarchy and allow
room for longer labels.

## In the application

The palette is defined once, in `rust/theme.rs`, and both desktops render
from it. Tests there hold every preset to 7:1 for terminal text, 4.5:1 for
ANSI colours and secondary labels, and 3:1 for the cursor and focus marks.
Bright black, which carries dim text such as shell suggestions, needs 3:1,
and the black or white that is invisible on its ground by convention (ANSI 0
on dark presets, ANSI 15 on light ones) is exempt.

| Role | Kajo Ink (default) | Kajo Paper | Meaning |
| --- | --- | --- | --- |
| Ground | warm Ink `#191816` | Paper | Terminal field, title bar, tabs, status line |
| Text | Paper | Ink | Terminal and native text |
| Cursor | Signal block | Signal block | Where typing goes (a red Signal cursor block) |
| Focus | Sun | Ink | Active tab, active pane, selected row: a 2 px bar |
| Attention | Signal | dark Signal | A tool asked for attention, or a terminal rang in a tab not showing (on macOS also the open tab, while another app is in front or the window is minimized); always beside words. The macOS Dock icon counts these tabs in the system's own badge |
| Selection | Machine | Machine tint | Selected terminal text; an instrument's primary action |
| Detail | Neutral (mixed) | mixed | Inactive tabs, paths, hints, key caps |
| Graph lanes | the terminal's blue, green, magenta, cyan, yellow, red | the same | One colour per lane, blue (a data path) first and red (attention) last; 3:1 on the rail |
| Marks | text, detail, green, yellow, Signal, blue | the same | A plugin row's status words (`plain`, `quiet`, `good`, `warn`, `bad`, `accent`); 4.5:1 on the rail |

The frame is derived from the terminal colours, so custom colours carry the
window with them. **Neutral Dark** keeps the same roles without the warmth.

- The terminal dominates. Chrome is one 36 pt bar, a hairline, and one
  line under the terminals that is always there: it shows a status message,
  the keyboard hints or nothing, and keeps its height, so a message never
  resizes a terminal (a resize clears its selection and redraws full-screen
  programs). A message keeps to one line; its whole text is in the tooltip.
  No pills, cards or gradients. A mark is a coloured word beside a label,
  never a filled chip, and a graph lane always ends at a named commit.
- The palette and Workspaces float over the terminal and appear in the next
  frame. There is no slide-in animation, and Esc always returns focus to the
  pane that had it. (On Linux, Workspaces is still a modal dialog that opens
  after its list loads.)
- Native type for interface text (11–13 pt; the palette and Workspaces
  search fields are 15 pt), monospace for paths, revisions and key caps. One cursor block (Sun) marks where typing goes in a search field.
- Keyboard first, discoverable second: the title bar shows **Commands ⌘K**,
  and a one-line hint lists the first shortcuts until dismissed.
- When an instrument needs a target, offer what Kajo already knows (open
  shells, workspaces) before a file browser.

## Interfaces and writing

- Leave the terminal unobstructed and let it keep its conventional keys.
  Make commands discoverable and return focus to the originating tab when
  leaving a temporary panel.
- Show observable state, the worktree a command acts on, and what went
  wrong. Do not infer session state from terminal bytes or present missing
  evidence as success.
- Write like a systems manual: start with the operation, use verbs, and give
  working examples. Put the humour in the composition, not in error messages.
- Use actual Kajo windows and disposable demo repositories for screenshots.
  Keep captions factual and do not capture personal paths or transcripts.
- Avoid gradients, glass, hacker pastiche, dashboard cards, decorative
  badges, and claims the application cannot demonstrate. Subtle paper
  texture or halftone can belong in editorial work, never in a small icon.
- Keep supporting views in a narrow, left-aligned rail. Use native
  interface type for headings and prose, monospace for paths and revisions,
  and a hairline only where it separates different responsibilities.
  A terminal theme changes the terminal field, text, selection and ANSI
  palette; it does not recolour the platform's window controls.
- In Return, put outstanding attention first, separate new publications
  from earlier material, and label who supplied the information. Keep
  review and dismissal separate. Never move focus for a background
  publication or expand Return automatically. Only offer a terminal jump
  when the origin is still live; show exit observations as history.

## Asset map and upkeep

- `assets/branding/kajo-master.png`: immutable source artwork, on the social card and on
  the start page of the iPhone app.
- `assets/branding/kajo-icon.svg`, `kajo-icon-plain.svg` and `kajo-icon-small.svg`:
  the app icon. `kajo-{64,128,256,512,1024}.png` are made from the first, `kajo-48.png`
  from the second and `kajo-{16,32}.png` from the third. `kajo.icns`, the macOS bundle
  asset, has the second at 32 px and the first above. `kajo-square-1024.png` is the first
  without its margin and corners, opaque, for the iPhone, which rounds it itself. Linux
  installs the supported
  hicolor sizes under the application ID. There is no Windows target.
- `assets/branding/github/`: the 2:1 card that opens the README and is
  the repository's social preview. It carries its own background and uses
  the master. Do not add a stock illustration or a second
  master. The card follows the False Systems site's cards: paper `#f1ebdc`, ink
  `#171715`, oxide `#c75b36`, Geist and Geist Mono, the unchanged False
  Systems logo, and the master on an ink panel. To
  regenerate `social-preview.png`, render `social-source.html` at
  1280 × 640 with headless Chrome; it loads the fonts from Google Fonts
  and the master by relative path: `"/Applications/Google
  Chrome.app/Contents/MacOS/Google Chrome" --headless --hide-scrollbars
  --window-size=1280,640 --force-device-scale-factor=1
  --virtual-time-budget=4000 --screenshot=social-preview.png
  social-source.html`.
- `assets/branding/diagrams/`: diagrams of running behaviour; update them
  if the depicted contracts change.
- `assets/branding/salomoniko/`: the tribute picture of 0.3.0, after the film
  *Salomonico* (1972): a prompt, a portrait in dots and a cursor, in the colours above.
  The portrait is a photograph of the actor Reuven Bar-Yotam by Fritz Cohen, 1970, which
  Wikimedia Commons lists as public domain; name the photographer where it is shown.
  It is not a logo: do not use it as an icon.
- `assets/branding/screenshots/`: real app captures. Keep the workflow,
  platform, and disposable data source in the accompanying captions.

The [1280 × 640 social preview](assets/branding/github/social-preview.png)
is the share image. [GitHub's social preview rules](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/customizing-your-repositorys-social-media-preview)
allow uploads for public repositories. Kajo is public, so upload it under
Settings → General → Social preview; GitHub has no API for this. Leave
visibility and the False Systems avatar unchanged. The README shows the
same image from the repository, whatever this setting says.
