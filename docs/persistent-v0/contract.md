# Resource and attachment contract — KPT1 / kajo.cells/1

**Status:** experimental protocol; both ends must match. Authority lives at the execution location. The following decisions describe code, not obligations on the shipping direct shell.

| Decision | Owner and rationale | Rejected for v0 |
|---|---|---|
| ADR-01: one independent owner per hosted terminal | A detached process holds its lifetime file lock, sole PTY master, child handle, emulator, replies and bounded scrollback. A short-lived command manages the catalogue. A fault in one job need not take out every other terminal. A running zero-client resource is normal. | A permanently running per-user broker adds a shared failure domain; per-window PTYs cannot survive app exit. One owner per terminal costs memory; see measurements. |
| ADR-02: replicate rows, not program output | The host resolves widths, cursor, attributes and terminal mode transitions. Each client maintains a disposable grid. Reattach starts at a new full cut; no raw byte replay or historical re-triggering of terminal side effects. | Snapshot-plus-VT remains a research comparison at e6e0202, not a silently negotiated downgrade. Would require compatible hidden parser state and a single responder even during replay. |
| ADR-03: separate persistence domains | Private file record: host/resource/incarnation, label, initial host directory, optional project label and creation-time Kajo reference. Git owns live worktree membership; Kajo owns Projects and retained Return records. The owner owns live memory, not workspace backup. | A launch description cannot checkpoint a shell, Vim buffer or agent. No remote filesystem replication, transcript scraping or automatic restart. |
| ADR-04: use the existing local/native interfaces | Native widget displays sanitized paint; host/relay runs only for a requested resource. The remote relay is a fixed command over existing system SSH, not a service listening on the network. | No tmux production dependency, mandatory daemon, GPU rewrite, cross-host discovery service, identity provider or mandatory an external backend. |
| ADR-05: explicit ownership transfer | A single short renewable lease controls writes and PTY dimensions. Other clients may clip the view at their own dimensions. A stalled or disconnected controller cannot keep a lease indefinitely. | Merging input or negotiating the minimum of observer sizes can change an interactive program behind the writer's back. |

## Resource operations

The handle is three 128-bit random identifiers in hexadecimal separated by colons: host, terminal, incarnation. Creation persists the fence before launch. Never retry a failed create as though it were the same execution. Names need not be unique. The handle identifies; it does not grant write permission.

| Operation | Semantics |
|---|---|
| create / new | Validate name, host-local directory, profile, limit and lines to keep; create a private record; launch a new owner and PTY. `new` additionally attaches. Shell runs on the host, not the originating device. It is the program that `SHELL` names, with the environment of the process that asked, less a pane's tokens and the variables by which SSH and the terminals and multiplexers known to Kajo name a connection or a pane (`ELSEWHERE` in `io.rs`). One that Kajo does not know stays. The environment is never written to the record. |
| list / inspect | Enumerate that host only. Distinguish running, child-exited, stopped, unknown; live observations include PID, screen size, attachment/lease state and drop counters. A partial list carries warnings and CLI status 4. A list asks its owners side by side and waits 400 ms for each: one that does not answer is `unknown` and holds up no other terminal; `inspect` waits 3 s. An unreachable host is not an empty host: the CLI says in one line why it has no answer, from `ssh`'s own last words or because Kajo's helper cannot be started there, and gives up on a host that does not complete a connection within 10 s or an answer within 20 s. After the second, what was asked may still have been done. |
| attach / detach | Check handle and capability profile, send a complete grid at one sequence, then deltas. Dropping the view only releases that connection, not execution. No automatic new incarnation. The relay sends its profile and the first grid, then asks the owner's state: if the PTY has ended, it passes on every frame up to the end before it acknowledges the attachment, and reports an error instead if the view is lost before that end; if the state cannot be read, it reports an error instead of acknowledging. For a live PTY it acknowledges at once, so a view the owner drops just then can still be acknowledged and then ends as lost. An `ERR` at sequence 0 is the relay's own (a refused or partly written command, or its failure) and does not end the view; the owner numbers view events from 1, and an `ERR` from it ends the view with its reason. |
| seen / joined | For a viewer that can be far away. It sends `RENEW` with sequence 1, which an older relay takes for an ordinary renewal of control; one that knows it answers `SEEN`. From then on the viewer says `SEEN` with the sequence of the newest update it has, and the relay lets only so much be on the way beyond that: 16 KiB at least, up to 1 MiB while the answers come as fast as the fastest so far, less again once they take 60 ms longer. What does not fit is joined to one `JOINED` frame: the first sequence it covers (u64), then rows as in `ROWS`, the newest of each; the frame's own sequence is the last. A viewer refuses one that does not follow the update it has. One update can always go, and the last screen comes before the end whatever was seen. A viewer that does not ask gets every update at once, as before. |
| submit | Text for the terminal (UTF-8; no control characters but newline, return and tab; typed, not pasted) with a client-chosen request id, after `FEATURES` reports `receipt-v1`. The current lease holder only. Every submission whose id the owner reads gets exactly one `RECEIPT`: refused, written, partly written (with the byte counts), or for a repeated id its original receipt or "duplicate"; it is never written twice. The relay answers "refused" for a read-only attachment or an unreachable owner, "busy" while one is outstanding (no queueing), and "unknown" when the answer was lost; it refuses typing until the receipt, so Enter cannot overtake the submission; and the owner refuses a submission whose caller has gone before it was handled, so a relay that gave up never has it written later; the client then says "may have been sent" and never resends. "Written" means the terminal driver took the bytes, not that a program read them. See [input receipts](../input-receipts.md). |
| acquire / release / resize | Input+resize are one lease. Observer-only relays reject acquisition. Owner verifies lease on every mutation. Heartbeat originates in the front end, expiry at most five seconds. Acquisition is not a steal. Taking over is a request of its own (`ACQUIRE` with `take-over` to the relay, and one byte after the duration to the owner), for a person who asked for exactly that: the owner replaces the lease in one step, so the earlier holder's next mutation or heartbeat is refused as lost and nothing it still had on its way is written. A mutation the owner has begun is finished first. An owner from before this is asked in the ordinary way, and named as too old only while somebody else has control; a relay from before it answers busy. A desktop pane's relay executes nothing after a refusal, because a key can already be on its way; taking over stands behind such keys, so it also ends that. |
| history / search | Host-local scrollback budget 512 KiB, or as many lines as `create --lines N` asked for: from 0, at most 60,000, and up to one engine page more; page up to 64 rows at the cut, text only, excluding wide-character continuation cells. An exact sequence mismatch requires refresh. Limited search results explicitly say partial. No screen reader should interpret these rows as application commands. |
| read | One viewer's own place in the earlier output, with its selection and its search (`LOOK`, op and frame kind 26). Only between a pane, its relay and an owner of the same build, on one computer; it is not part of what a phone or another computer may rely on. It needs no lease, reaches no program and moves nobody else's screen. See below. |
| result | Deliberately publish a selected file/line and human description to the existing host-side Kajo Return mechanism. Not a transcript or history subscription. |
| stop | Pause the direct shell and await kernel confirmation so it cannot launch its next queued command. Force-stop the live PTY foreground group and every other process group found in the shell's session (background jobs included; the session is scanned until a pass finds nothing new, and a background job owned by another user is reported as not signalled rather than failing the stop, while such a job in the foreground still fails it; under Linux `hidepid=2` (not `hidepid=1`, which keeps process folders visible) another user's background job is not seen at all, so it is neither signalled nor reported; on macOS, a group refused because all its members have exited but are not yet reaped counts as ended), reap the direct child, send attached viewers an explicit end, and await the owner lifetime lock before reporting CLI success; for a graceful shutdown use the program’s own exit command; persist the stop fence. Cannot end a process that left the session (setsid, daemonised). Ends live memory/history. |
| remove | Forget only confirmed stopped metadata; never stop implicitly. Explicit `remove HANDLE --lost` can forget an unconfirmed resource only if its owner lifetime lock is free. Does not signal a saved PID. |

Creation writes metadata under `creating-ID`, syncs it, then renames that
directory to the execution ID before starting the owner. Only a published ID
can serve. Staging is reported as partial (list exits 4). The next creator
under the catalogue lock discards only recognized staging files, never an
unexpected lock, writer or socket. After publication even a missing socket is
not proof that launch failed. Inspect the handle; never retry create blindly.

Sources: [catalogue and operations](../../Experiments/PersistentTerminal/src/registry.rs), [PTY and local authentication](../../Experiments/PersistentTerminal/src/io.rs), [state actor and lifecycle](../../Experiments/PersistentTerminal/src/lib.rs), [Kajo CLI lookup](../../rust/cli.rs).

## Wire and rendering

[Framing / opcodes](../../Experiments/PersistentTerminal/client-core/src/protocol.rs), [cell codec](../../Experiments/PersistentTerminal/client-core/src/wire.rs), [pinned engine adapter](../../Experiments/PersistentTerminal/src/engine.rs), [SSH, presenter and key decoding](../../Experiments/PersistentTerminal/src/client.rs) are the normative experimental encoding. Two distinct boundaries: the local owner accepts 55-byte request headers (magic, opcode, 16-byte incarnation, 32-byte capability, LE u16 length, at most 8192 payload bytes); the attachment/SSH stream uses a 17-byte header (KPT1, kind, LE u64 sequence, LE u32 length, at most 4 MiB). Capability keys never go in handles. The RPC envelope carries management arguments as data, not shell source.

Negotiate exact `kajo.cells/1:rows,rgb,style,width,grapheme,history,key-v1,mouse-v1,wrap-v1`. Capabilities beyond the cell profile are asked for separately with `FEATURES` (op 23), so peers that never ask are unchanged; `SUBMIT` is op 24 and `RECEIPT` frame kind 25. Ten LE u16 projection fields precede replacement rows: dimensions, cursor position, active screen, visibility, pending wrap, keyboard flags, history depth, mouse mode. Every row carries its index and byte length; each column has a host width tag, style flags, UTF-8 grapheme and optional RGB foreground/background. Full state on new geometry; incremental rows thereafter. Reject duplicate row indices, incomplete geometry changes, control text and missing/out-of-order sequences. Attributes are inline: no dynamic dictionary, generic compression, accumulated unbounded deltas, or persistent resumption cursor. These are choices to revisit against bandwidth and actual rich workloads.

At column zero, bit 15 of the style word marks a soft wrap **to the next row**.
It travels with the row, including in deltas, and is not a paint attribute.
This differs from the cursor's pending wrap: a full last column alone does
not imply continuation. Owners, relays and clients must all agree on
`wrap-v1`. Older executions keep running but require their matching tools;
the new relay rejects an older owner before acquiring control.

The owner coalesces adjacent PTY reads within a bounded 2 ms/256 KiB batch, never across a command fence. A program can mark its output as one frame (DEC private mode 2026). Viewers get such a frame when it is finished, or as it is after one second, at a resize, when another viewer attaches or reads earlier output, and at the end; a direct tab does the same, and also shows it as its first screen and when the user moves the view. Observer queues are bounded; disconnect a slow observer rather than stalling the PTY. Reattach starts a fresh full cut. Only the host emulator answers terminal queries. The client interprets local gestures, translates supported keys/pointer events into typed requests; the host encodes mode-dependent keys, mouse and bracketed paste. Plain typed text travels as terminal input. A PTY write acknowledgment is not delivery to a foreground application. No client automatically retries uncertain input.

```mermaid
sequenceDiagram
  participant A as Kajo A
  participant O as Host owner
  participant S as PTY shell
  participant B as Kajo B
  A->>O: exact profile + handle, acquire
  O-->>A: full grid at n, controller lease
  A->>O: key under lease
  O->>S: encode once and write
  S-->>O: output, host alone parses and replies
  O-->>A: changed rows, n+1
  Note over A,O: Disconnect, release or lease expires. No retry of key.
  B->>O: same handle, new observer attachment
  O-->>B: new full cut, then ordered updates
  B->>O: explicitly acquire after release, or take over
  Note over B,O: Missing owner is unknown, never a restarted shell.
```

The opt-in Mac pane sends a whole clipboard paste as one `KEY` request:
ASCII `paste:` followed by at most 8,186 bytes of UTF-8 text with the
same character restrictions as submission: the client sends a space for
each control character that is not allowed, and one newline for CR LF. Under a single control check
the owner validates the text and samples bracketed-paste mode before
writing the complete encoding (including both delimiters when enabled).
This is typing, not a submission: partial delivery is possible and is
never replayed. A host without this key refuses it; there is no fallback
that sends the payload separately. An unbracketed shell can act on pasted
newlines. The CLI's existing keys and the submission ledger do not change.

### Reading away from the running screen

A desktop pane asks through its relay; one request is on its way at a time. The request is a
16-byte name that the relay chose, and what to do as JSON: scroll, go to a place, search,
select, copy or leave. A press names the view it was made on, by the sequence of a live frame or
by the number of an earlier answer, because output may have moved the text since. The owner
remembers where the running screen stood in its last eight positions; a press on anything older,
on another size or on the other screen selects nothing. A press that selects a word or a line
also brings the text that was shown there, and selects nothing if that changed. A text too long
for one request goes ahead in parts. A press that a drag may follow brings none: as in an
ordinary tab, the drag selects what stands in its cells by then, and the view shows which.

The answer is JSON with the place, the match, the selection and the text of a copy, and then the
whole view in the cell codec, with one row more if the view stands between two rows. A viewer
checks it as it checks live frames, and refuses cells outside the grid. An answer without rows
means that the viewer is at the running screen, with nothing selected or searched; the owner has
forgotten it then. Live frames go on as before, and a changed screen makes a reading pane ask
again.

One answer starts no further step of a search after 6 ms, so that a long one does not hold up the
shell for long; the pane asks again until it ends. An owner keeps eight readers, and the one it heard of least recently
gives way. An owner from before this refuses the operation. The relay then sends an empty answer,
and the pane shows the running screen only, as before.

### What a program tells its tab

Titles, the bell and the cursor's shape are not on the screen. A desktop pane's relay asks the
owner for them on a connection of their own (`SIGNS`, op and frame kind 27), and the owner
answers with how they stand and then again whenever one changes: JSON with the title, a
count that goes up when the bell rang, and the cursor's shape and whether it is steady. The
count lets a pane that missed something see that the bell rang. The relay asks before it reads
the first screen, and says how they stand before it says that the pane is attached, so any bell
after that marks the tab. If the owner is too busy to answer at once, the relay asks again, and
what rang until then counts as before. These frames have sequence zero
and are no part of the order of screens. As with `LOOK`, this is between parts of one build on
one computer: the relay for other computers does not ask, and an owner from before this refuses.
Then the tab keeps its folder's name, and no bell marks it.

### Whole keys and the mouse

What a key or a click sends depends on what the program asked for, and only the owner knows
that at the moment it arrives. So a desktop pane that has control says what happened (`HAND`,
op 28): JSON with a key and what it is to a program that does not ask for whole keys, a pointer
event in xterm's button codes, or rows turned on the wheel. Letters go as text while the last
screen says that the program asks for no whole keys. The owner makes the bytes, often none, and checks the lease as it does for `INPUT`. Movement and the wheel are dropped while the
program does not read or the relay is behind: they never cost the control of a terminal. If a
program took part of one, the owner sends the rest before anything else. A key or a click fails
as typing does.

The owner's signs say whether it takes these (`hand`). An owner that does not say so gets a
key as `INPUT` or `KEY`, and nothing of the mouse. The relay for other computers refuses them; a phone has `KEY` and `MOUSE`.

### Where the shell is

The signs also have the process ID of the shell (`shell`) while it runs, for a pane on the same
computer. The desktop reads the shell's directory from the system with it, as it does for its
own shells: never from what a program prints. It is null once the shell has ended, also
while something it left behind holds the terminal open: the owner says so within ten seconds. A pane
that lost its owner forgets it, because the system may give the number to another program. It
grants nothing: only the owner signals the shell. The relay for other computers never asks for the
signs, so the number stays on this one.

### Grids larger than 160 × 60

Every viewer draws 160 columns and 60 rows. One that draws up to 512 × 256 says so with 1 in the
sequence field of the `CAPS` frame with which it attaches, which older relays ignore. The relay
then asks the owner for the view with five bytes: the frame count (u32) and 1. An owner from
before this answers `invalid attach frame count`, and is asked again with the four bytes it
knows; it takes no larger grid.

An owner refuses an attachment that did not say it while the grid is larger, and ends such a
view, with the reason, when the grid becomes larger. It never limits the size for a viewer.
A desktop pane asks for more than 160 × 60 only once the owner's signs say that it takes that
(`large`).

### Native history pages (#97)

The owner owns retention, the sequence and the VT row wrap flags. A relay
that understands native history asks the owner for FEATURES with
`history-v1` when the client sends `repeat-total-v1` with the FEATURES
envelope sequence set to 1. Sequence zero keeps the receipt-only answer.
Older relays ignore the sequence, preserving repeat receipt support.
Only a supporting pair answers `receipt-v1,history-v1`. An empty probe
keeps its existing receipt-only answer. The CLI's 14-byte PAGE is unchanged.

The interactive CLI sends `repeat-total-v1` with FEATURES envelope sequence
2 to distinguish short PAGE errors from other commands. The relay keeps
the receipt-only answer and prefixes generic command ERR diagnostics at
sequence zero with `0x1f 0x03` for PAGE or `0x1f 0x04` for other commands.
These tags never change control; busy and lost lease keep their existing
tags. Short PAGE replies are ordered. Only a failure of the latest wanted
page displaces the live status. Older relays ignore the opt-in; untagged
errors are always displayed and may be ambiguous when commands overlap.

Native PAGE is 22 bytes, little endian: ticket and sequence (u64 each),
exclusive end row (u32), limit (u16, 1–32). Both position fields at MAX
mean newest; otherwise the owner requires the exact sequence. The reply
is a PAGE at envelope sequence zero: ticket, one status byte (1 expired,
2 unavailable, 0 data). Data continues with sequence (u64), total retained
rows (u32), then the last min(limit, end) rows before end, oldest first.
Each row has a wrap bit in one byte, UTF-8 byte length (u16) and text.
Continuation cells contribute no duplicate glyphs. A page over 32 KiB is
unavailable, never a successful truncated page. Only retained rows count;
the protocol makes no completeness claim about earlier evictions.

The relay runs one native page RPC at a time outside its command loop.
The client core validates the ticket, cut, count and text independently of
the screen. The binding holds one request or unread page, after control
events and receipts. See `kajo_client.h` for native paging and search.
Direct Mac panes use the same bounded read on their engine worker, with
a local output/resize revision rather than presentation frame numbers.
No history operation sends input or updates live geometry.

## Trust and failure boundaries

Same Unix account is the local security principal: owned 0700 catalogue, private socket and 0600 files, same-UID peer checks, owner capability, lifetime file lock. SSH uses authenticated host key, existing account, no PTY, agent/X11/port forwarding or multiplexed SSH connection. SSH config and engine installation must be trusted; a fully authorized remote shell user can run management commands separately. An observation-only view is not a sandbox for a malicious process under the owner UID. No application OSC clipboard, file-mediated graphics or remote command strings are forwarded to the local terminal. Paste/clipboard initiated by the user is different. Resource and transport bounds are not OS CPU/disk quotas.

| Event | Outcome |
|---|---|
| Close pane/tab/window, kill UI, cut SSH | Attachment dies. Other observers and host job continue. Reattach to existing identity: an attached view still running does so by itself, as an observer, and sends nothing typed while it was cut off. |
| Lose SSH or a relay mid-command | Outcome unknown unless independently inspected. Never replay input. No inference that the shell exited. |
| PTY output reaches EOF | Final accepted grid remains visible in an attached view. The direct child can exit earlier: a descendant holding the slave can still write. If the shell was already reaped while something still holds the terminal, Stop retires the terminal without signalling anything, says so in its reply ("processes still holding the terminal were not signalled"), and the resource can then be removed. After EOF, stop the owner to release retained state. |
| Kill owner / host reboot / logout policy kills owner | Cannot restore live PTY or memory. Catalogue may remain; report unknown, not an invented exit. The stopped marker requires explicit successful stop. |
| Client laptop sleeps | Local workload cannot make progress during system sleep. Independent remote host may continue; VM on that laptop is not independent power. |
| Owner busy | A call that cannot be queued is answered "owner busy; nothing was done; retry". Control calls have their own queue and are served between bounded batches of output, so output cannot starve them. A failed lease renewal that is not the owner's refusal leaves control held. |
| Program not reading its terminal | User input waits up to 250 ms for the program to read more, and two seconds in all, and reports the number of bytes that reached the terminal. The output of the program is collected meanwhile, up to 256 KiB beyond the 256 KiB that already wait for the owner: one that answers every character would otherwise stop reading. Never resend. The owner retries only the unwritten suffix of terminal replies, including resize reports, without waiting on the program. While replies are pending, input is refused with zero bytes written, never queued. New reports that do not fit the 8 KiB buffer are omitted whole. A program that reads whole lines, as a shell does while it starts, gets only lines of up to 1,023 bytes on macOS and 4,095 on Linux; the system drops the rest without an error. Text with a longer line is refused with zero bytes written while such a program is in front. A direct tab waits up to three seconds for it to read keys instead, and then sends the text as it is. A hard reply write error disables input; inspection and Stop remain available. `reply_drops` counts omitted reports and abandoned batches, not short writes. |
| Permanent host loss, disk full, incomplete metadata | No backup guarantee. Incomplete catalogue means partial/unknown. A Git remote backs up only what was pushed. No automatic execution from metadata or application output. |
