# Attachment, reconstruction and failure contract

**Verified in this prototype:** [KNP1 wire encoder](../lab/host/protocol.rs), [state owner and decoder](../lab/host/main.rs), [OS endpoint and peer checks](../lab/host/io.rs), [complete lab interface and limits](../lab/host/README.md). KNP1 is intentionally not a published stable API. SSH is the interoperable authenticated transport, not a terminal persistence or render protocol. An SSH login with its own new PTY is not attachment.

```mermaid
sequenceDiagram
 participant C as Native client
 participant H as Execution owner
 participant P as Shell + foreground job
 C->>H: Verify SSH peer / local peer, discover host and exact attempt
 C->>H: Attach expected incarnation, read-only, compatible profile
 H->>C: Full B state or A snapshot at sequence N
 P-->>H: PTY output, host parses once and answers queries
 H-->>C: Ordered B updates or A VT / resize from N+1
 C->>H: Request separate controller lease
 C->>H: Input or resize while lease valid
 Note over C,H: Lost connection: stop sending, delivery can be unknown
 P-->>H: Output continues with zero attachments
 C->>H: Fresh verified connection, same host + incarnation
 alt Same running attempt
 H-->>C: Fresh full state at M, then M+1 onward
 else Replaced, unreachable or incompatible
 H-->>C: Refuse or mark unknown, never create a replacement implicitly
 end
```

**Sequence cut.** Attach is serialized with output and resize by one owner. Bootstrap and subscribe at the same cut; otherwise an update can disappear or be applied twice. Attaching a third viewer must not consume dirty state intended for the first two. A applies original ordered bytes and size transitions to a restored compatible emulator with replies disabled. B only paints structured state; a dirty row must never be interpreted as originating VT. Gap, duplicate, wrong first frame, incompatible version, interrupted snapshot or wrong incarnation: discard uncommitted replica, keep last good frame labelled disconnected, request a new full cut. No reissuing past input. One terminal has one app-visible geometry; smaller observers crop/scroll, larger ones add margins. Resizing the canonical grid is a controller operation; applications receive tty size changes. Independent observers are not separate Vim layouts.

**Proposed negotiations before product use.** Client advertises protocol major/minor, frame ceiling, display/graphics support, packed widths, keyboard protocol and compatible engine snapshot identifiers/limits. Host selects a profile or rejects; incompatible A may choose complete B, never silently consume new snapshot bytes. Bind epoch + sequence to every resumable update and history page. Track the host’s terminal capability contract (TERM/terminfo, responses, modes); do not advertise features merely because an attached display supports them. Send typed key/mouse/paste intents for B, encoded once against current host modes; IME preedit stays local, commit text once. Raw UTF-8 input in this experiment is not a full keyboard protocol. For A a replica is never entitled to answer queries, change the clipboard or launch helpers during bootstrap. First production transport can use a fixed system-SSH subsystem/helper and bounded frames; no public network listener or new crypto. Benchmarks justify connection reuse but not trusting an unauthenticated resident proxy.

**History is a separate contract.** Three ranges are different: active viewport, scrollback in the authoritative emulator and bounded raw event tail. The lab's structured protocol transmits a history *count*, not its rows. The disk capture records coverage, raw event frames and attempted cursor; it is not a playable checkpoint. Proposed paging: identify primary/alternate screen and reflow generation, snapshot exact sequence, oldest/newest logical line IDs and completeness; bounded pages include grapheme widths, wrap provenance and style/image references. Reflow/truncation invalidates stale page cursors explicitly; an observer cannot move the authoritative viewport. Eviction, redaction, expiry and disable-recording must remain possible. Retained output can contain passwords or private source even if it was never typed into this app. Default to bounded ephemeral retention; persist selected data deliberately.

| Failure or trust issue | Evidence, policy or outstanding gate |
|---|---|
| Wrong host, stale resource, two writers | SSH key checks + separate catalogue fence + execution incarnation; owner tests overlapping/expired leases and observer-denied input/resize/interrupt/stop. A name/PID is never control authority. Use independently revocable per-device observe/control/stop grants before sharing outside a trusted OS user. |
| SSH loss or lost input acknowledgement | Queued input is not delivery proof. Stop sending, clear focus, recheck identity, seek explicit control after reconnection. A replacement may return identical-looking text; the [remote negative check](../results/remote/final/run.log) distinguishes it. No automatic retransmission of keys, interrupts, create or stop. |
| Slow/stalled observer, oversize frames, flood | Per-view bounded queue and worker; detach slow observer and take a fresh snapshot. Limits on frames, subscribers, history and catalogue. [Flood test](../results/host/live.log) evicted stalled viewer while owner drained >1 MiB. One actor still serializes expensive snapshots and parsing. CPU admission, per-principal quotas, queue/wakeup profiling and caps on all producers needed. |
| Exit, host crash, stale socket, failed create | Report direct child status only when observed. Natural child exit need not imply owner exit. Explicit stop records matching reaped child; absent owner without evidence = unknown, never PID-kill or auto-respawn. Intent without a confirmed incarnation remains unreconciled in catalogue. Implement safe orphan inspection/cleanup with proofs of identity and idempotent creation before release. |
| Corrupt disk, full disk, SIGKILL mid-write | Private temp+sync+rename for manifests and captures; caps, write errors not success. Crash across two stores (e.g. Return saved but receipt not recorded) can leave partial results. No global transaction, quota enforcement for unrelated/untrusted writers, or tested ENOSPC/reboot recovery of this particular host. Exercise fault injection and enforce cleanup before release. |
| Scope of SSH / same-UID trust | SSH authenticates remote host and SSH user; socket peers behind SSH are local forwarders, not uniquely identified remote devices. A same-UID shell can access private same-user files. CLI runs with owner privileges; a read-only forwarded socket with no writer secret passed these scoped denials, not full isolation from same-account administrative shell access. Host and SSH config, binaries and their directories must be trusted. Never distribute the management capability to an observer. |
| Output side effects | Treat titles, URLs, OSC clipboard, image requests, status and restart proposals as data. Deny clipboard read/write, URL open, local file loads and device replay by default; explicit trusted UI action only. Historical snapshots must be inert. Fixtures do not prove comprehensive safe handling of all output. Do not expose native snapshot decoder directly to untrusted peers without bounded validation and fuzz coverage. |
| Login/logout, restart, physical host loss | Login session policies differ across macOS launchd and Linux user managers/PAM; setsid alone is not a logout guarantee. Offer lifecycle status and host availability, not false durability. Restore spec/checkpoint as a new attempt; restore files from separate verified backup; nothing resurrects unsaved process memory. |

**Independent review: implementation edges.** The lease is checked at admission; the PTY worker's queue contains plain bytes, not the lease epoch. Old queued bytes may arrive after a new controller takes over. There is no input request ID or exactly-once delivery. Before shipping, specify a takeover boundary, drain/cancel and acknowledge it explicitly while reporting uncertain delivery. A new multi-frame attachment after natural EOF can currently get bootstrap then transport EOF, rather than a usable final-state marker. The PTY reader also treats non-interrupted read errors as EOF (Linux slave closure commonly yields EIO); other failures must become unknown/failed reads rather than clean termination. Both require failure tests. Archived ranges now validate bounds, event types, frame lengths and contiguous sequences before publication and on read; no digest authenticates the bytes or detects a same-length payload mutation. These are not integrity-protected backups.

The direct local path keeps its existing performance and trust boundary by construction *if left untouched*; equality of a future integrated implementation remains to be measured. No proposed control here is authority to edit Git, approve an agent action, change a external task backend Operation, or give a remote machine access to the Mac clipboard.
