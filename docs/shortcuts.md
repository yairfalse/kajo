# Keyboard shortcuts

These are Kajo’s default shortcuts. **⌘** means Command, **⌥** means Option,
and **⇧** means Shift. A dash means there is no default shortcut for that
platform.

| Action | macOS | Linux |
| --- | --- | --- |
| Open the command palette | **⌘K** | **Ctrl+Shift+K** |
| Open Workshop | **⌘⇧K** | — |
| Open a shell in a new tab | **⌘T** or **⌘⇧T** | **Ctrl+Shift+T** |
| Go to the next / previous tab | **⌘⇧]** / **⌘⇧[** | **Ctrl+Shift+Page Down** / **Ctrl+Shift+Page Up** |
| Go to a numbered tab (1–8) or the last tab (9) | **⌘1–9** | — |
| Split the current tab | **⌘D** | **Ctrl+Shift+D** |
| Focus the other pane | **⌘⌥O** | **Ctrl+Shift+O** |
| Widen / narrow the active pane | **⌘⌥=** / **⌘⌥−** | **Ctrl+Alt+=** / **Ctrl+Alt+−** |
| Close the active pane | **⌘W** | **Ctrl+Shift+W** |
| Find text in scrollback | **⌘F** | **Ctrl+Shift+F** |
| Next / previous match | **⌘G** / **⌘⇧G** | **Ctrl+Shift+G** / **Ctrl+Alt+Shift+G** |
| Increase / decrease text size | **⌘+** or **⌘=** / **⌘−** | **Ctrl++** or **Ctrl+=** / **Ctrl+−** |
| Reset text size | **⌘0** | **Ctrl+0** |
| Copy / paste in the terminal | **⌘C** / **⌘V** | **Ctrl+Shift+C** / **Ctrl+Shift+V** |
| Open a file preview | **⌘P** | **Ctrl+Shift+P** |
| Inspect the selected commit | **⌘⇧I** | **Ctrl+Shift+I** |
| Review working changes | **⌘⇧R** | **Ctrl+Shift+R** |
| Start an agent | **⌘⇧A** | **Ctrl+Shift+A** |
| Open Agent Sessions | **⌘⇧S** | **Ctrl+Shift+S** |
| Jump to the next attention request | **⌘⇧N** | **Ctrl+Shift+N** |

**Find** searches the active pane’s in-memory scrollback. In the search
field, **Enter** and **Shift+Enter** move through matches. **Esc** returns
focus to the shell.

**New Shell** and **Split Terminal** start in the active local shell’s
working directory when it is available. Each pane
has its own process and scrollback. Drag the divider or use the pane
shortcuts to resize; closing one pane leaves its sibling running.
Choose **Split Terminal Below** in the palette for stacked panes.

The palette also opens a shell in a folder of your choice, switches to
registered worktrees, opens **Terminal Settings**, and shows **Return**
for the active workspace. [Return](return.md) uses the original workspace
even when the shell changes directories.

**Rename Tab** is in the command palette. A name covers both panes and
overrides shell titles while the tab is open. Save it blank to restore
the automatic title.
Use **Move Tab Left** or **Move Tab Right** to reorder tabs without
interrupting shells; on Linux, you can also drag a tab.

The palette opens over the terminal at once and gives focus back to the
shell when you press **Esc** or click outside it. On macOS the title bar's
**Commands ⌘K** opens it too, and a one-line hint under the terminal lists
the first shortcuts until you choose **Got it**.

To change a binding, highlight a command in the palette and use **Set
Shortcut**. Use **Clear Shortcut** to remove a binding or **Use Default**
to restore the built-in key.

New bindings use the same stored form on both desktops. For example,
`primary+shift+n` means **⌘⇧N** on macOS and **Ctrl+Shift+N** on Linux.
Kajo also reads existing macOS and GTK shortcut spellings. If both desktops
previously saved the same key for different commands, each keeps the command
recorded there until you reassign the key.

Kajo names every command whose saved shortcut would be replaced, including
commands from disabled plugins, and asks before saving. If Kajo cannot read
`shortcuts.json` on startup, the default shortcuts still work and the status
line reports the error. Repair the file before editing shortcuts.
