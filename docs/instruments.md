# Instruments: Kajo's plugin reference

An instrument is an ordinary executable that Kajo runs from the palette. It
reads one JSON request on standard input and prints one JSON reply, a native
view or an error, on standard output. The design and the trust rules are in
the [public plugin contract](git-plugin.md#public-plugin-contract); this page
is the reference for writing one.

## How Kajo runs an instrument

Kajo starts the manifest's absolute `executable` directly, with the
manifest's `arguments` as its argument vector. No shell runs and nothing is
looked up on a search path.

- **Working directory:** for a `worktree` or `worktree_selection` command,
  the root of the verified checkout, as `git rev-parse --show-toplevel`
  prints it; this is also the request's `worktree`. For a `none` or
  `selection` command, `/`. Text and JSON plugins follow the same rule.
- **Environment:** emptied, then `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, plus
  `HOME`, `LANG`, `LC_ALL` and `TMPDIR` copied from Kajo's own environment
  when they are set. Nothing else is passed: no terminal, pane or attention
  token, and none of your shell's variables. Name any other program by its
  absolute path, for example as a manifest argument.
- **Standard input:** a JSON plugin gets the request and a newline, then end
  of file. A text plugin gets the selected text for a `selection` or
  `worktree_selection` command and an empty input otherwise.
- **Standard output and error:** stdout is the reply. stderr is diagnostic:
  after a nonzero exit, Kajo shows it with the exit status. More than 8 KiB of
  stderr is an error.
- **Process:** the instrument runs in its own process group. When the
  deadline passes, or its view closes before a command without `confirm`
  finishes, Kajo sends the group SIGTERM, then SIGKILL 50 ms later.
