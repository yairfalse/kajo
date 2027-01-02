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
| Copy / paste in the terminal | **⌘C** / **⌘V** | **Ctrl+Shift+C** / **Ctrl+Shift+V**, or a right click |
| Open a file preview | **⌘P** | **Ctrl+Shift+P** |
| Open Terminal Settings | **⌘,** | — |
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
On macOS, click the pane you want to close, then click **Close Pane** in the
title bar. On Linux, click the close button beside that pane’s title.
Choose **Split Terminal Below** in the palette for stacked panes.

Leaving a shell, with `exit` or **Ctrl+D**, closes its pane too, and with its last pane
the tab. An agent's pane closes when the agent ends without an error. A pane stays,
marked as ended, when what it shows may say why: an agent ended with an error, a signal
ended the program, or the shell failed within two seconds of its start.

The palette also opens a shell in a folder of your choice, switches to
registered worktrees, opens **Terminal Settings**, and shows **Return**
for the active workspace. [Return](return.md) uses the original workspace
even when the shell changes directories.

**Rename Tab** is in the command palette. You can also double-click a tab (Linux) or
right-click it. A name covers both panes and
overrides shell titles while the tab is open. Save it blank to restore
the automatic title.
Use **Move Tab Left** or **Move Tab Right** to reorder tabs without
interrupting shells; on Linux, you can also drag a tab.

The palette opens over the terminal at once and gives focus back to the
shell when you press **Esc** or click outside it. On macOS the title bar's
**Commands ⌘K** opens it too, and a one-line hint under the terminal lists
the first shortcuts until you choose **Got it**.

To learn what a command does before you run or bind it, highlight it in
the palette and choose **Describe** (on Linux, **Alt+D**). It shows where
the command comes from (Kajo itself, or which plugin and which program it
runs), what it takes, such as the active worktree or the terminal
selection, its shortcut and default, and what a rebinding moved: a default
another command now holds, or one this command took. **Set Shortcut…**
there goes straight on to recording.

**Inspect Commit** and **Open File Reference** use the active pane’s
registered local worktree, not a path inferred from the text. Describe
lists the selection required; check the worktree in the confirmation.
On the Ghostty Mac build, hosted selections remain available to Find and
Copy but are not passed to local commands or plugins. Choose a local
repository explicitly to inspect it beside hosted output.

To change a binding, highlight a command in the palette and use **Set
Shortcut** (on Linux, **Alt+S**). Use **Clear Shortcut** to remove a
binding or **Use Default** to restore the built-in key, unless another
command now holds it: **Describe** says which. On macOS, record **⌘** with a letter or
digit, optionally with **⇧**, **⌥** or **⌃**. On Linux, record
**Ctrl+Shift** with a letter, optionally with **Alt**, **Super**, **Hyper**
or **Meta**: Shift turns a digit into a symbol, which GTK would never match.
The palette's own key and the copy and paste keys are refused, and on macOS
also **⌘Q**, **⌘A** and the tab keys **⌘1–9**.

New bindings use the same stored form on both desktops. For example,
`primary+shift+n` means **⌘⇧N** on macOS and **Ctrl+Shift+N** on Linux.
Kajo also reads existing macOS and GTK shortcut spellings. If a file gives
one key to two commands, only one of them gets it; reassign the key to
choose.

Before a key moves from another command, Kajo names that command, or says
how many commands are not available here (such as those of a disabled
plugin), and asks first. If Kajo cannot read `shortcuts.json`, every
default shortcut still works and the status line reports the error. Set
Shortcut then refuses, so the file is never overwritten; repair it first.
