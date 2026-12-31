# Configure Kajo

Open **Terminal Settings** from the command palette. Open terminals preview
font, size, line spacing, cursor and theme as you change them; **Save** keeps
them, and **Close** or **Cancel** restores the saved look. Scrollback and shell
changes apply when saved. Reducing the scrollback limit can discard older
lines. Changing the shell does not restart any existing shell.
Use **Choose Font** to select an installed monospace family or restore
**Automatic**. You can still type a family name.
Use [the palette's shortcut editor](shortcuts.md) for key bindings.

The local terminal settings file is `preferences.json` in Kajo's data
directory:

- macOS: `~/Library/Application Support/Kajo/`
- Linux: `${XDG_DATA_HOME:-$HOME/.local/share}/kajo/`
- Either: an absolute, private directory specified by `KAJO_DATA_DIR`

The file is optional. To make one by hand, start with:

```json
{
  "version": 1,
  "terminal": {
    "font_family": null,
    "font_size": 13,
    "line_spacing": 1.0,
    "theme": "kajo",
    "cursor": "system",
    "shell": null
  }
}
```

| Setting | Values and defaults |
| --- | --- |
| `font_family` | Installed monospace family, or `null` for JetBrains Mono where available, then the platform monospace fallback. |
| `font_size` | 8–48 points; defaults to 13. Per-pane zoom does not write the file. |
| `line_spacing` | 1.0–1.5 times the normal cell height; defaults to 1.0. |
| `theme` | `kajo` (**Kajo Ink**: Paper type on warm Ink, the red cursor block), `light` (**Kajo Paper**: the same identity on Paper), or `dark` (**Neutral Dark**: untinted). Defaults to `kajo`. The title bar, tabs, status line and instrument panes follow the theme, and the window uses the matching light or dark appearance; window controls stay native. |
| `cursor` | `system`, `block`, `bar`, or `underline`; `system` is a block. Every shape blinks when the desktop allows it: GNOME's cursor blinking setting on Linux, and Reduce Motion turned off on macOS. |
| `colors` | Optional overrides for the selected preset. See below. |
| `scrollback_lines` | 0–100,000 lines; defaults to 10,000. Explicit limits travel with the file. |
| `shell` | An absolute path to an executable, or `null` to use `SHELL` and the platform fallback. Applies to new shells only. |
| `lasting_unset` | Linux: names of variables that a new lasting shell does not get, such as `["MY_SOCKET"]`, at most 64. They come on top of the ones that Kajo always leaves out. `HOME`, `SHELL`, `PATH`, `PWD`, `TERM`, `COLORTERM`, `TERM_PROGRAM` and names that begin with `KAJO_` cannot be left out. Omitted by default; a Kajo from before this setting refuses a file that has it. |

Omitted terminal fields use these defaults. Kajo reads on startup and when
you reload in Terminal Settings; it does not continuously watch the file.
Invalid settings use the built-in defaults on startup. An invalid file is
reported and left in place, including when a save would otherwise replace it.
Correct or move the file and reload. Saving through Kajo writes the file
atomically. If a previously configured shell disappears, Kajo keeps the
file and opens the default shell.

To create your own color scheme, add this inside the `terminal` object
and use **Reload** in Terminal Settings:

```json
"colors": {
  "background": "#171717",
  "foreground": "#F2E8D5",
  "selection": "#4A5D78"
}
```

Omitted colors come from the chosen preset. Optionally add `ansi` as an
array of exactly 16 `"#RRGGBB"` strings, in normal then bright ANSI order.
Any other value makes the whole file invalid, so the defaults apply. The window frame follows
custom colours too: its ground is your background, and secondary labels are
mixed from your background and foreground until they are legible. If your
background would hide the red cursor block, the cursor uses your foreground.
Both desktops read the same table (`rust/theme.rs`), so a theme looks the
same on macOS and Linux.
**Reset to Defaults** fills in the default settings without applying them
until you save; this also removes custom colors.

## Move terminal preferences to another machine

Export to a new file outside Kajo's data directory, then copy it to the other
machine. The `set -C` prevents the shell from overwriting an existing file.

```sh
(set -C; kajo preferences export > kajo-preferences.json)
kajo preferences import kajo-preferences.json
kajo preferences import kajo-preferences.json --apply
```

Export reads saved terminal preferences, or the built-in defaults if none
are saved, and writes versioned JSON to standard output. Import without
`--apply` validates and prints the settings it would use without writing
them. Omitted settings use defaults. Applying replaces saved terminal
preferences atomically, rather than merging individual settings, and
refuses to overwrite an invalid local file. Close Kajo before applying to
avoid a concurrent save, or reload Terminal Settings afterward.

Export sets `shell` to `null` and leaves out `lasting_unset`. Import rejects
a file that sets either and keeps the destination's own values. Set them on
the destination through Terminal Settings. The transfer does not include
shortcuts, plugins, workspace state, context, shell environment, tokens or
terminal history. Fonts must be installed separately.

On macOS, set `KAJO_RENDERER=cpu` at launch to select Core Graphics in
place of SwiftTerm's default Metal path.
