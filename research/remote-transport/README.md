# Salomoniko: remote transport research

**No production transport is selected.** The experiments support a shape, not a winner:
Kajo's application protocol runs unchanged over a local Unix socket, system SSH, Quinn
and Iroh; a small host-side gateway is the only component that touches the network; and
authorization is decided per operation from device grants, never from the fact that a
connection authenticated. Quinn was the most predictable candidate here. Iroh did what
Quinn cannot (found a direct path through NAT by itself, worked over a relay with UDP
unused) and also produced every unexplained failure in this study. Both need the real
network tests listed under "Not run" before either is chosen.

Research snapshot: 10 December 2026. Nothing in this directory is production code, and
no production file was changed. The prototype builds on the
[native execution lab](../native-execution/README.md) (KNP1, the per-terminal owner).
Evidence labels as there: *measured*, *verified* (read in source or upstream text),
*inferred*, *proposed*, *not run*.

## What was built

[`lab/`](lab/README.md) is one crate, `kajo-transport-lab`.

| Piece | What it is |
|---|---|
| `Link` ([link.rs](lab/src/link.rs)) | The seam: "open a byte stream to terminal T". The application client ([client.rs](lab/src/client.rs)) is written once against it, synchronous, std only. |
| Unix link | Straight to the owner's private socket. No gateway. |
| SSH link ([ssh.rs](lab/src/ssh.rs)) | System `ssh` runs the gateway helper; its stdio is one multiplexed stream. No SSH library. |
| Quinn link ([quic.rs](lab/src/quic.rs)) | Direct QUIC, one stream per operation, both ends pinned by certificate fingerprint. |
| Iroh link ([iroh_link.rs](lab/src/iroh_link.rs)) | Iroh 1.7.0 on noq 1.7.0; the endpoint id is the identity. Explicit tickets, no discovery service. |
| Gateway ([net.rs](lab/src/net.rs)) | Host side. Bridges each stream to the owner's Unix socket, enforces grants, attaches the owner capability for authorized devices only. |
| One-stream mode ([mux.rs](lab/src/mux.rs)) | All of a terminal's operations on one stream, for the architecture comparison. |
| `raw-host` | A PTY with no emulator: the raw streaming baseline. |
| `netlab` | Userspace UDP shaper: delay, bandwidth cap, blackout, new source port. No root. |

The owner process is untouched: the unmodified `native-host` from the earlier research
ran on Linux and macOS. *Measured:* the same conformance sequence (discover, inspect,
attach A and B, lease, input, resize, history, the three refusals) passed on all four
transports against a real Linux PTY ([results](results/README.md)).

## Findings

**1. The transport-independent seam holds.** One client, four transports, no change to
the owner or to KNP1. The remote paths add a 5-byte-plus-name preamble per stream and
nothing else. Cost of the seam on a same-machine path, keystroke to parsed state, p50:
Unix 0.23 ms, QUIC 2.2 ms, SSH 2.5 ms, Iroh direct 2.1 ms, Iroh through a local relay
4.1 ms. The structured protocol cost 0.2 to 0.5 ms more than raw PTY bytes on the same
link. These numbers are dominated by scheduler wake-ups on an idle machine (they *fell*
to about 0.6 ms under load), so they rank nothing.

**2. Stream architecture matters only when the link is the bottleneck, and then it
matters a lot.** *Measured* on a shaped path, 40 ms round trip, 5 Mbit/s, QUIC:

| Arrangement | Other traffic | Keystroke to state, p50 |
|---|---|---:|
| Separate streams | none | 43 ms |
| Separate streams | 256 MiB transfer | 126 ms |
| Separate streams, gateway prioritises control | 256 MiB transfer | 124 ms |
| One stream per terminal | transfer on another terminal's stream | 127 ms |
| One stream per terminal | 1 MiB transfers on the same stream | 1,710 ms |
| One stream per terminal | 256 MiB transfer on the same stream | no reply in 8 minutes, aborted |

A single stream makes a keystroke wait for every byte queued ahead of it. Separate
streams bound the damage to the bottleneck's queue. Sender-side priority changed
nothing measurable: the delay was in the network queue, not in the sender. SSH is
single-stream by construction and behaved exactly like the one-stream row. *Measured*
with kernel shaping (netem, same 40 ms and 5 Mbit/s): 44 ms quiet, 1,749 ms behind
1 MiB transfers, and behind a 256 MiB transfer no keystroke was answered before its 5 s
lease expired.

**3. Connection migration and reattachment are different things, and both are needed.**
*Measured* with Quinn through the shaper, a viewer attached throughout
([transcript](results/connectivity/quic.log)):

| Event | Same connection? | Viewer stream | Process and shell state |
|---|---|---|---|
| Far end sees a new source port | yes | survived | untouched |
| Client moves to a new socket | yes | survived | untouched |
| 3 s blackout | yes | survived | untouched |
| 45 s blackout (idle timeout 30 s) | no, second connection | lost, reattached about 5 s after the path returned | same PID; output printed during the outage was in history |
| Client frozen 45 s | no, third connection | lost, reattached 67 ms after resume | same PID, shell variable intact |

Migration is QUIC's job and needs no application code. Anything longer than the idle
timeout is an application reattach: new connection, same incarnation checked, fresh
full state. The client refuses to reattach to a different incarnation.

**4. Iroh's benefits are real and so are its rough edges** (1.7.0, released the day of
this study):

- *Measured:* a Linux client behind the VM's NAT connected through a local relay in
  19 ms (p50) and moved to a direct path unaided; relay-only operation (no UDP path at
  all) worked with 4.1 ms keystroke p50.
- *Measured:* without a relay, connecting took 1.03 s every time (n=20). With one, 4 to
  19 ms.
- *Measured:* through the public n0 relays from this machine the path never went
  direct and round trips were 1 to 3.8 s. This Mac routes through a VPN and both peers
  chose a relay in another continent; it is a statement about this route, not Iroh.
- *Measured, macOS:* after a handshake over 127.0.0.1 every later send failed with
  `EADDRNOTAVAIL` (Iroh pins the source address; trace in
  [results](results/README.md)). With the VPN tunnel address in the ticket beside the
  Wi-Fi one, 6 of 15 dials connected within 5 s; Wi-Fi only, 15 of 15.
- *Measured, not explained:* an Iroh gateway that had run 1 h 50 min stopped accepting
  connections; a fresh process with the same code accepted at once.
- *Measured* with a real firewall dropping all outgoing UDP on the client: Quinn gave up
  at its timeout; Iroh connected through the relay at once (keystroke p50 3.9 ms).
  Blocked in the middle of a live direct connection, Iroh kept the same connection and
  the same view, but requests stalled for more than 10 s before the relay path took
  over, and it had not returned to the direct path 15 s after the block was lifted.
- 254 crates and a 14.7 MB stripped binary against Quinn's 59 and 2.9 MB.

**5. The owner needs two changes before any remote use.** Under a sustained flood it
drops calls without a reply (its event queue is full), so a remote client cannot tell
"host overloaded" from "network lost", and an interrupt can be lost. And a viewer of a
flooding terminal is evicted repeatedly (up to 4,138 times in one run). Both are owner
defects the transport cannot repair. This is a research observation, not a release qualification.

**6. Dependency isolation works as a build boundary.** Default build: 1 crate, std only,
0.66 MB. SSH helper: 12 crates. Quinn: 59. Iroh: 254. The direct local path never loads
a runtime ([study](studies/dependencies.md)).

## Read next

- [Decision records](decisions/README.md): four proposals and what would overturn each.
- [Security analysis](studies/security.md): identity, pairing, revocation, relays, 0-RTT.
- [Dependency analysis](studies/dependencies.md): versions, licences, advisories,
  maintenance, s2n-quic and quiche.
- [Results](results/README.md): every number, its topology and what it does not show.
- [Lab](lab/README.md): how to reproduce.

## Not run

These were asked for and could not be done from this machine. Nothing here stands in
for them. (A real UDP block, Iroh's fall-back to its relay and SSH on a shaped link were
added on 11 December with root in the Linux guest; they are in the findings above.)

- Connections across two real networks, real NAT types, a carrier-grade NAT.
- Wi-Fi to mobile hotspot transition and real interface changes. Address changes were
  emulated (new socket, new source port) on one machine.
- Real laptop suspension. A frozen client process stood in for it.
- Replay of captured 0-RTT data. Only acceptance and refusal were tested.
- On-the-wire byte counts; client CPU; macOS resource figures.
- How long Iroh's switch to the relay takes (between 10 and 44 s here) and why it did
  not switch back; a multi-day soak.
- s2n-quic and quiche were reviewed, not prototyped.
