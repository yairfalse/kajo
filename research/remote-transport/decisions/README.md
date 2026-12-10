# Decision records

Status of all four: **proposed**, from research, 10 December 2026. None selects a
production transport. Each says what was observed, what is proposed and what evidence
would overturn it. Numbers are in [results](../results/README.md).

## 1. The transport is a replaceable byte-stream provider behind one seam

**Context.** Kajo owns the application protocol, terminal identity, lifecycle,
attachment and authorization. It must not implement QUIC or cryptography.

**Observed.** One synchronous, std-only client and the unmodified owner ran over four
transports. The only thing a transport had to supply was "open a bidirectional byte
stream, close it, tell me when it died". Nothing in KNP1 changed.

**Proposed.** Keep that seam (`Link`). The owner listens only on its private Unix
socket. A separate host-side gateway terminates each network transport and bridges
streams to that socket. Path facts (direct or relayed, addresses, round-trip time) are
reported for display and never used for a security decision.

**Overturned if** a transport needs semantics the seam cannot express, for example
unreliable datagrams for input, or if bridging through a gateway process costs
measurable latency against an in-process listener on a real network. On the
same-machine path the gateway added under 0.3 ms.

## 2. One stream per operation class, never one stream per terminal

**Observed.** On a 5 Mbit/s, 40 ms path a keystroke waited 126 ms behind a bulk
transfer on separate streams, 1.7 s behind 1 MiB on the same stream, and indefinitely
behind 256 MiB. Sender-side priorities did not help: the queue was in the network.

**Proposed.** Where the transport has streams (QUIC, Iroh): control and input on
short-lived streams of their own, live state on one long stream per view, history and
bulk each on their own stream, with stream receive windows as the per-view memory bound.
Where it has one stream (SSH): the multiplexer must chunk bulk replies and interleave,
and bulk transfer over SSH is best-effort and rate-limited by the gateway.

**Also proposed, owner side.** A full event queue must answer "busy" explicitly, and
interrupt and stop need a path that output cannot starve. A viewer that falls behind
should be moved to "latest full state when you catch up" rather than disconnected.

**Overturned if** real networks show the opposite ordering, or if per-operation streams
exhaust stream limits under real use (64 concurrent channels per connection was the lab
cap and was never reached).

## 3. A connection proves a device; grants decide what it may do; early data is off

**Observed.** A paired device with `observe` could read and was refused input and stop
with an explicit error. An unpaired device was closed at connect. Removing a device's
grant line cut its open connection within about 300 ms. A client pinning the wrong host
key failed the handshake. With early data disabled the gateway refused it.

**Proposed.**
- Host and device identities are long-lived keys; each side pins the other's public key
  at pairing. No certificate authority, no account.
- The gateway maps a device to `observe`, `control`, `stop` per host (per terminal
  later). The owner capability never leaves the host; the gateway attaches it for an
  authorized device and only then.
- Control still requires the owner's short exclusive lease. Transport authentication
  never substitutes for it.
- 0-RTT is disabled at the gateway (`max_early_data_size = 0`; Iroh's accept side never
  takes early data). If it is ever enabled for speed, only `identify`, `inspect` and
  read-only attach may be served from it; create, stop, lease, input and resize must
  wait for the handshake to finish.
- A relay is an untrusted forwarder. It learns which endpoints talk, when and how much;
  it must never be able to read or alter terminal bytes. Self-hosting must stay possible.

**Overturned if** the pairing flow cannot be made usable without a third party, or if a
review finds the gateway's injection of the owner capability a worse confused-deputy
risk than giving devices their own delegated capabilities.

## 4. Network code lives in an optional component the local path never loads

**Observed.** Default build 1 crate, std only. SSH helper 12 crates. Quinn 59. Iroh 254.
Stripped binaries 0.66, 0.79, 2.9 and 14.7 MB. The local link never started a runtime.

**Proposed.** Ship the gateway as its own binary, started only when a person enables
remote access for a host, and the client-side links as an optional component of the
app. An ordinary direct shell and a local persistent terminal must work with that
component absent. Cargo features are the compile-time fence; the separate binary is the
run-time one. SSH is the first remote transport: it needs no new listener, no new
cryptography and 12 crates.

**Overturned if** two binaries prove unworkable for distribution on either platform.

## What this does not decide

Quinn versus Iroh. Quinn was predictable in every test and needs a reachable UDP port,
which most hosts behind home routers do not have. Iroh removes that requirement and
brought 4 times the dependencies, a release cadence of days, a macOS send failure on
loopback paths, unreliable dialing with a VPN address in the candidate set and one
unexplained stall after long uptime. A real UDP block showed the trade plainly: Quinn
failed, Iroh carried on through its relay, after a stall of more than 10 s when the
block arrived mid-connection. The tests that would settle it are the ones under
"Not run" in the [report](../README.md): two real networks, a real suspend, and a soak
of days.
