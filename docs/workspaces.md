# Workspaces

**Workspaces** in the command palette is a searchable list of saved, recent,
and currently open workspaces. On macOS it opens over the terminal without
an animation; on Linux it opens as a dialog once the list has loaded. Either
way, type to filter, **Enter** opens, **Esc** returns to the shell. A workspace identifies a
starting directory. It does not need Git. If you have not opened a folder
yet, choose **Open Directory Shell** in the palette.

- Choose a workspace to switch to its most recently focused live pane.
  Its shells, running jobs, and scrollback stay where they were.
- The picker shows **Needs attention** when Return has an outstanding
  request for a listed workspace. Opening the workspace or jumping to a
  pane does not dismiss it.
  The picker reads this status when opened; open **Return** to read and dismiss
  requests. If the attention history cannot be read, the picker says so and
  you can still open a workspace.
- **Previous Workspace** switches to the last different workspace that
  still has a live pane. It does not create a new shell.
- Use **Save Workspace** to name the active workspace and record the
  current tab order and names, directories, and whether a split is
  alongside or below another pane. Save it
  again when you want to update the name or layout.

If there are no live shells for a saved workspace, opening it from the
picker or directly by directory creates fresh shells in the recorded layout.
It does not restore scrolling, commands,
environment, or process state. Kajo does not restore layouts automatically
at launch. Unavailable pane directories are skipped; if no saved pane
can open, Kajo uses the workspace folder if it still exists. No alternative
directory is silently substituted for a missing workspace folder.

**Forget** removes the shortcut and saved layout. It does not remove the
directory, stop live shells, or delete [Return](return.md) history. Naming a
workspace does not move its Return history. Changing directory with `cd`
does not change the workspace association of a live shell.

Workspace navigation is stored in `navigation.json` in Kajo's private
[data directory](configuration.md), separate from portable preferences,
Git registrations in Workshop, and Return. Kajo keeps up to 12 unnamed
recent directories and 32 named workspaces, with at most 24 tabs per saved
layout, subject to the desktop's live-pane limit. It does not record
ordinary directory changes in the recent list.
If the saved navigation file is unreadable, Linux still lists live
workspaces and leaves the file untouched.
