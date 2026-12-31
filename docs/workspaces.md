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

## Open work, on every machine

`kajo work` lists what is open on this machine: each terminal with a program in front, in
any terminal app, with its folder and how long it has run. Terminals at a prompt are only
counted. Work with a stated purpose comes first, then the newest. A shell that runs a script, or a loop typed at its prompt, is listed like any other
program: Kajo looks at what the shell was started with and at its terminal's settings, and
neither leaves the machine. A shell started with options that Kajo does not know is listed even at
its prompt. Two things typed at a prompt cannot be told from it: a wait for
a single key that is not shown, and in `sh` and `dash` on Linux a loop of the shell's own.
The list is read from the system when you ask, so it includes tabs that were open before,
and Kajo does not have to run.

```sh
kajo work                          # this machine
kajo work --ssh desk --ssh server  # and these two, over your own SSH
kajo work --json                   # the same for a program
```

To see them all without naming them each time, add each machine once:

```sh
kajo machine add desk              # a name from your SSH settings
kajo machine add me@server.example # or user@address
kajo machine list
kajo machine remove desk
kajo work --all                    # this machine and all of these
```

**Open Work** in the app shows the same page: one group for each machine, with
the account whose work it is. A machine that does not answer within six seconds is marked with
when it was last seen, and what was open then stays on the page, marked **then**. It may still
run: a machine that cannot be reached has not ended its work.

The list and each machine's last answer are kept in Kajo's data folder on this machine, for
its owner only; removing a machine removes its answer too. No machine is told about another,
and `kajo work` alone asks nobody else. Each machine you want to look from needs its own list.

Where Toimija sessions run, the list says what each one is for, in the words of its
`--intent` or of `toimija intent`. Without Toimija you see the program and its folder. What
runs in terminals that a piece of work opened, as an agent does for its commands, is named
with that work. What Toimija remarks or warns of is counted in the list, and `--json` has the
words.

Another machine needs `kajo` and `kajo-host` of the same version, and an SSH login that asks
nothing. Kajo is found there on the `PATH` that SSH gives, then in `~/.local/bin`,
`/usr/local/bin` and `/opt/homebrew/bin`, then in `Kajo.app`. One that cannot be reached, or whose Kajo is older, is listed as **Not known** and
hides none of the others; the command then ends with exit code 4, as it does when any answer
is incomplete.

The list holds names of programs, folders, start times and stated intents. It never holds
arguments, because these can contain secrets. It does not say whether work goes well, is
finished or waits for you. On a Mac, a program of another user, such as one under `sudo`,
has no name and no age in it.

`kajo-host rpc` answers the same request, `work`, for a client such as the phone app. There a
piece of work in a [lasting terminal](terminal.md#lasting-shells-in-the-linux-app) carries the
handle that opens it; work in an ordinary tab has none, because only its window can show it.
