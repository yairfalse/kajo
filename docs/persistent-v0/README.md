# Persistent Terminal v0: keep the execution, detach the view

**Experimental and not in a release yet.** On Apple silicon, a build from source installs the host beside `kajo`. The opt-in CLI creates a named shell in a real PTY and attaches an interactive full-screen view inside an ordinary Kajo pane. Closing Kajo does not stop that owner. Reopening the view does not launch another shell. This works locally on macOS and Linux, and over system SSH to a Linux host. A direct local shell still makes no host, SSH connection or catalogue. The evidence supports trying this slice, not making it the default.

[Resource and attachment contract, decisions and failure semantics](contract.md) · [Measurements, reproduction and acceptance gaps](validation.md) · [Raw evidence](results/) · [Host, view and tests](../../Experiments/PersistentTerminal/)

## Try it

For the proposed iPhone experience, open the [offline design walkthrough](iphone/index.html) or read the [interaction notes](iphone/README.md). It uses sample data, not a running host.

Build on **each execution platform**; the two binaries must be siblings. On Apple silicon and on Linux `make build` does this too, into `.build/ghostty` and `.build/ghostty-linux`; the Mac release has both since 0.3.0, the Linux packages do not. Use a trusted, private engine installation; see [verified engine artifacts](validation.md#engine). From the repository root:

```sh
export KAJO_VT_LIB_DIR=/absolute/path/to/verified/library-directory
make persistent
# In a Kajo shell, from this checkout:
.build/kajo terminal new build "$PWD"
```

Press **Ctrl-]**, then **d** to detach. You can also simply close the app. In another Kajo shell run `.build/kajo terminal list`, copy the full handle and run `.build/kajo terminal attach HANDLE --control`. The name is a human label, **not** a mutable identifier. Two attachments can watch; only one can write or resize. For a script, `.build/kajo terminal watch HANDLE` attaches read-only without a terminal and prints the verified screen as JSON: at once, at `--until SEQUENCE`, or once the stream is `--quiet MS`, all within `--timeout MS` (10 s by default). Its `status` says whether that screen is live, ended or only last seen, or that the terminal was unavailable, with the host's reason when it gave one; it exits 0 only when the target was reached. To submit text and learn what happened to it, `.build/kajo terminal send HANDLE TEXT` (text only: no control characters but newline, return and tab) takes control, submits once and prints the outcome as JSON: written, partly written, refused, busy, duplicate, or may have been sent. It never resends. Inside the attached view, Ctrl-] then **s** opens a one-line draft on the status line; what you type stays there, off the terminal. Enter sends it once with a receipt, followed by a carriage return, and the status line says what the receipt says, or that it may have been sent if the connection went first; it is never resent. Enter needs control, and without it says so and keeps the draft; Esc cancels. Use Ctrl-] then **r** to release and **a** on the other interactive attachment to acquire. An explicit `--observe` attachment cannot take control. If the connection drops, the attached view keeps the last screen, says so on its status line and reconnects by itself, always as an observer: press Ctrl-] then **a** to take control again (the host can answer "busy" for up to 5 s while the lost connection's control lapses). Keys typed while it is cut off are dropped, never sent later; detaching while cut off says the outcome is unknown. Over SSH, a network that goes silent without closing is noticed only by SSH's keepalive, after about 40 s. Ctrl-] then **h** opens retained history; **[** and **]** page, **R** refreshes and **q** returns to live output. On a changing history cut, request a new page. Inspect before ending work:

```sh
.build/kajo terminal inspect HANDLE
.build/kajo terminal search HANDLE 'compiler error'
.build/kajo terminal result HANDLE src/lib.rs:10 'Review diagnostic'
.build/kajo terminal stop HANDLE
.build/kajo terminal remove HANDLE
```

For a remote terminal provision the same version of the helper on the approved host, configure the user's SSH alias and known-host key, then use `.build/kajo terminal --ssh ALIAS new build /absolute/remote/worktree`. Use the same prefix to list and attach from another authorized client. By default SSH runs `kajo-host rpc` on the host's PATH; `KAJO_REMOTE_HOST_BIN` may instead name its absolute executable. The syntax, projector and mouse/keyboard path are the same as local. No credentials are provisioned by Kajo. Return records belong to Kajo **on the execution host**, not automatically to a different device.

## What goes where

```mermaid
flowchart LR
  W[Kajo pane: native SwiftTerm or VTE] <--> P[Structured cell presenter]
  P <-->|local pipe or authenticated SSH stdio| R[Short-lived host helper]
  R <-->|private Unix socket| O[Resource owner: parser, history, input lease]
  O <-->|PTY master| S[Shell session and foreground job]
  R --> C[Host-local identity catalogue]
  R --> K[Existing Kajo project lookup and selected Return results]
```

This version does not implement a new GPU renderer or claim SwiftTerm and VTE have identical font shaping. It uses their native text presentation for a **generated** paint stream; it does not feed application escape sequences to the client. The main trade-off is visible on quiet Wayland: the additional path takes about 9 ms at the median in the nested compositor fixture. See the distribution rather than treating this as a universal cost.

## Release decision

Keep direct shells unchanged. Keep this branch opt-in. Before bundling it: qualify the engine ABI and platform packages on all supported architectures; close input, text, accessibility and graphics gaps; measure actual physical displays, multi-device disconnect and suspension; replace the shell-based view entry with an optional discover/create/attach control using these same operations. Do not advertise post-reboot process recovery, terminal migration or synchronized files. No central daemon, external multiplexer, an external backend client or cloud account is needed.
