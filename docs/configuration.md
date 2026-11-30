# Configure Kajo

Open **Terminal Settings** from the command palette. Font, theme and scrollback
changes apply to open terminals when saved. Reducing the scrollback limit can
discard older lines. Changing the shell does not restart any existing shell.
Use [the palette's shortcut editor](shortcuts.md) for key bindings.

The portable terminal settings file is `preferences.json` in Kajo's data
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
| `theme` | `kajo`, `light`, or `dark`; defaults to `kajo`. Applies to the terminal, not native controls. |
| `cursor` | `system`, `block`, `bar`, or `underline`. The explicit shapes are steady. |
| `colors` | Optional overrides for the selected preset. See below. |
| `scrollback_lines` | 0–100,000 lines; defaults to 500 on macOS and 10,000 on Linux. Explicit limits travel with the file. |
| `shell` | An absolute path to an executable, or `null` to use `SHELL` and the platform fallback. Applies to new shells only. |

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
**Reset to Defaults** fills in the default settings without applying them
until you save; this also removes custom colors.

To move preferences across machines, copy just `preferences.json` with the
apps closed. Review or remove the local shell path first: it is a program Kajo
will launch for new shells. Do not copy the socket, context, plugin registrations,
or workspace state as part of preferences. This file does not contain shell
environment, tokens, or terminal history. On macOS, set `KAJO_RENDERER=cpu`
at launch to select Core Graphics in place of SwiftTerm's default Metal path.
