# Local inspector protocol

The running Kajo app listens on `~/Library/Application Support/Kajo/socket` on macOS and `$XDG_RUNTIME_DIR/kajo/socket` on Linux. If no absolute Linux runtime directory is set, it uses the workspace directory under `${XDG_DATA_HOME:-$HOME/.local/share}/kajo`. The socket directory must be user-owned and inaccessible to other users; the socket is mode `0600`. Both sides check the user ID using kernel peer credentials (`getpeereid` on macOS, `SO_PEERCRED` on Linux). Processes running as that same user can publish inspections; this is not per-extension authentication. There is no TCP listener, command execution method, or terminal input method.

For isolated runs, set `KAJO_DATA_DIR` to the same dedicated, absolute directory for the app and CLI. Choose a short path in a trusted location; both platforms limit Unix-socket path length. Kajo creates the directory with mode `0700` if absent and rejects a symlink or a directory accessible to other users. This changes both the workspace and socket location.

On either desktop, `KAJO_DATA_DIR=/your/private/directory kajo open` starts a separate
instance rather than activating the default window. If that directory is
already locked by a running Kajo, switch to its window or choose another
directory. On macOS, `kajo open` returns once the app accepts publications on
its socket, so a script can publish right after it; if the app is not listening
within 10 seconds, it exits with an error. On Linux, `kajo open` runs the
desktop app in the foreground.

Send one UTF-8 newline-delimited JSON request per connection and read one reply. The only supported protocol version is `1`; unsupported versions fail. For inspection, `kind` is `commit`, `path`, `log` or `json`. `value` is a string, including when it contains JSON. Relative path and commit inspection need an explicit absolute local `directory`. A request never infers that a remote path maps to a local one.

A `log` request takes a plain text `value`, an optional `pane` and no
`directory`. The inspector removes terminal control characters other than
tabs and newlines, strips ANSI CSI sequences and shows `[No output]` for
empty text. It never runs the text. The usual publication and Return rules apply.

`kajo view log` drains standard input and sends one request at EOF, not a
stream of updates. It keeps up to 20 trailing lines within the last 128 KiB
of input, normalizes CRLF and CR to LF, and replaces invalid UTF-8. It marks
omitted output and prefixes a partial final line with an ellipsis. Use
`2>&1` on the producer to include standard error.

Inspection requests can include an optional `pane` hint. Kajo puts a
pane-specific value in each local shell's `KAJO_PANE_TOKEN`; the CLI copies it
to requests from that shell. Publishing does not change keyboard focus. When
the user dismisses the inspector, Kajo returns to that pane if it is still
open, or uses the pane that was active when the result arrived. The
hint carries no permission and is not the agent attention token.

```json
{"version":1,"kind":"json","value":"{\"runs\":[1,2]}"}
```

A successful reply follows installation of the native inspector model.
While Workshop, a plugin view such as Git, or Return is open, the result
waits instead and the reply still succeeds; it appears once that view is
closed. Only a newer published result replaces one that waits. On Linux,
plugin views and Return are windows of their own, so it waits until the last
of them closes:

```json
{"version":1}
```

An unsuccessful request replies with `error` and leaves the current inspector intact. Unauthenticated connections are closed. Request and reply frames are capped at 1 MiB, with a 512 KiB inspection payload limit; JSON additionally has node-count and depth limits. The JSON view keeps object members in source order and shows every member of a repeated key, marked "(duplicate key)", because parsers disagree on which value wins. Git output that exceeds 512 KiB is visibly truncated. A commit inspection spends at most 10 seconds in Git, and `kajo` waits up to 20 seconds for the reply. The app handles up to eight requests at once, so a slow inspection does not hold up other publishers; further clients wait in its bounded listen backlog. Each socket frame has a deadline. If the app briefly runs out of file descriptors or memory, it pauses and keeps listening; if its listening socket fails, the window says so and Kajo must be restarted before it accepts publications again. A stale socket after app exit is reclaimed on the next launch under the instance lock. A successful publication associated with a matching live pane can be retained in [Return](return.md), subject to its storage bounds. Kajo does not store a raw request log.

A `saved` request opens a previously retained result in the native inspector.
Its `value` is the reference printed by `kajo result save`; it takes neither
`directory` nor `pane`. It reads only the current profile's saved snapshot,
does not inspect the current file, and does not create another Return entry.
It waits behind an open view, as an ordinary publication does.
An invalid or unavailable reference fails without changing the open view.
The reference identifies local data; it is not a credential.

`kajo review SUMMARY [SAVED_DIAGNOSTIC]` uses a separate `review` kind with
the attention token and reason plus a `review` object in `value`: the canonical `worktree` root
and, if supplied, `diagnostic`, a saved result reference from that worktree
in the same profile. A review payload is at most 8 KiB. Kajo validates the
target and reference before marking the terminal. The review stays in the
originating shell's Return; the worktree is a separate, explicit target.

On macOS and Linux, a separate `attention` request may mark one open tab. Its `value` is a JSON string containing `token` and `reason`, with no `directory`. Each Kajo-launched shell or agent receives a random, ephemeral `KAJO_ATTENTION_TOKEN`; a tool or hook can pass it via `kajo attention REASON`. Peer UID alone does not authorize marking a tab. The token routes the request; it does not isolate processes that run as the same user or prove the identity of a tool. A reason is nonempty and single-line (up to 256 UTF-8 bytes). The token stops working when the originating pane closes. A request cannot move focus, run a command, or update the inspector. The user decides when to jump to the next live request or dismiss a retained request in Return.

Except in the shells of the opt-in Ghostty build on macOS, the terminal bell (BEL) also marks its pane, if the pane's tab is not the one on screen or, on macOS, another app is in front or the window is minimized. It is terminal output, so it needs no token and proves nothing about its sender. It carries no text, is not recorded in Return, moves no focus, and neither replaces nor clears a tool's request. Next Attention goes to every outstanding request before any bell. The mark clears when you see the tab or its program ends. On macOS the Dock icon shows how many tabs are marked, by a bell or a request, and nothing else about them.
