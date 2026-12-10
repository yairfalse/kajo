# Results

All measured on 10 December 2026 on one Apple M4 Pro Mac and its Lima Linux guest
(`linux-dev`, Linux 6.8, aarch64, user-mode networking, so the guest is behind a NAT
the Mac cannot dial into except through forwarded ports). Rust 1.97.1, release builds.
Owner: the unmodified `native-host` of the native execution lab, `/bin/sh -i` on a real
PTY, 80 by 24.

**Read these numbers as same-machine numbers.** Mac and guest share CPUs; the path is a
userspace network stack with about 1 ms round trip. Quiet-terminal latencies are
dominated by wake-up cost and *fall* under load. They show that each transport works
and what the seam costs; they do not rank transports for a real network. The Mac also
routes through a VPN, which is why the public-relay figures are so poor.

Times are microseconds unless stated, nearest-rank percentiles. "Keystroke to state" is
one character sent as INPUT until the first ordered state update after its admission
arrives on a mode-B view (the tty's echo, parsed by the host). "Raw echo" is the same
through `raw-host`, with no emulator. Leases are acquired outside the timed interval.

## Same operations on every transport

`kt LINK ops TERMINAL` passed over Unix, SSH, Quinn, Quinn one-stream and Iroh against
the Linux owner: discover, inspect, attach B and A, input refused without a lease,
lease, second controller refused, input, ordered update, resize, history with the typed
marker present, release, released lease refused.

## Establishment, attach and keystroke latency (p50 / p95)

| Route | Link | Connect + first reply | Attach, full state B | Raw echo | Keystroke to state |
|---|---|---:|---:|---:|---:|
| inside Linux | Unix | 43 / 116 | 124 / 267 | 35 / 148 | 233 / 2,537 |
| Mac to Linux | SSH (new `ssh` each time) | 6,988 / 12,177 | 489 / 611 | 1,946 / 3,002 | 2,533 / 5,425 |
| Mac to Linux | Quinn | 3,213 / 3,823 | 348 / 401 | 1,733 / 2,650 | 2,215 / 3,043 |
| Mac to Linux | Quinn, one stream per terminal | 3,250 / 3,323 | 359 / 417 | 1,730 / 2,814 | 2,209 / 3,409 |
| Linux to Mac | Quinn | 3,345 / 5,680 | 280 / 390 | 1,574 / 2,305 | 2,009 / 2,986 |
| Linux to Mac | Iroh, addresses only, no relay | 1,027,741 / 1,035,185 | 2,046 / 8,562 | 892 / 5,290 | 2,113 / 9,818 |
| Linux to Mac | Iroh, local relay, no UDP path | 4,436 / 5,696 | 3,729 / 4,836 | 3,837 / 4,374 | 4,059 / 4,562 |
| Linux to Mac | Iroh, local relay then direct | 18,859 / 32,751 | 534 / 929 | 389 / 762 | 682 / 1,068 |

n = 20 for connect, 200 otherwise. The "Iroh, addresses only" row ran while another
experiment used the machine; its tail is not trustworthy, its 1.03 s connect time is
(every one of 20 samples was between 1.027 and 1.039 s). Full output per link:
[linux-local](linux-local/summary.txt), [mac-to-linux](mac-to-linux/),
[linux-to-mac](linux-to-mac/). Raw samples for the Mac-side runs are the CSV files
beside each summary.

Iroh through the public n0 relays, Mac to Linux: the selected path stayed relayed for
the whole test, round-trip estimates 1.05, 1.77, 2.85, 3.82 s over 50 s, requests timed
out, and the 4 s lease expired during the conformance run. Plain HTTPS from both
machines to that relay took 0.74 to 1.3 s per request.

## Keystroke latency with other traffic on the same connection (p50, unshaped)

| Link | Quiet | Neighbour terminal flooding | History fetched in a loop | 256 MiB transfers in a loop |
|---|---:|---:|---:|---:|
| Unix, inside Linux | 233 | 265 | 223 | not applicable |
| SSH | 2,533 | 692 | 804 | 10,014 |
| Quinn | 2,215 | 560 | 925 | 3,046 |
| Quinn, gateway prioritising | 2,438 | 646 | 939 | 2,989 |
| Quinn, one stream per terminal (load on other streams) | 2,209 | 607 | 1,106 | 2,320 |
| Quinn, Linux to Mac | 2,009 | 617 | 869 | 18,001 |
| Iroh direct | 2,113 | 3,505 | 3,707 | 8,339 |
| Iroh relay only | 4,059 | 2,504 | 1,585 | 1,975 |

The flood is `yes` in a second terminal with a viewer attached through the same
connection. The owner evicts a viewer that falls four frames behind, so the viewer
reattaches continuously (between 3 and 4,138 evictions per run) and the load that
reaches the transport varies from 1 to 430 Mbit/s. The transfer column is the reliable
saturation case: the gateway generates the bytes.

## Shaped link: 40 ms round trip, 5 Mbit/s, 100 ms queue (Quinn, Mac to Linux)

[summary](shaped-40ms-5mbit/summary.txt). n = 100, or 30 where marked.

| Arrangement | Keystroke to state p50 / p95, ms |
|---|---:|
| separate streams, quiet | 42.6 / 58.8 |
| separate streams, 256 MiB transfer | 126.0 / 144.7 |
| separate streams, gateway prioritising, 256 MiB transfer | 123.9 / 142.5 |
| separate streams, 1 MiB transfers (n=30) | 126.1 / 147.4 |
| separate streams, history of another terminal in a loop (n=30) | 109.2 / 144.9 |
| one stream per terminal, quiet | 41.7 / 42.1 |
| one stream per terminal, transfer on another terminal's stream (n=30) | 127.4 / 145.8 |
| one stream per terminal, 1 MiB transfers on the same stream (n=30) | 1,709.6 / 1,761.6 |
| one stream per terminal, 256 MiB transfer on the same stream | no reply in 8 minutes; aborted |

The last "history on the same stream" case in the summary carries almost no load (that
terminal's history was a few kilobytes) and shows nothing.

**SSH under kernel shaping** ([summary](netem-40ms-5mbit/summary.txt), netem on the
guest's interface, 40 ms and 5 Mbit/s, n=30): quiet 43.9 / 44.9 ms; 1 MiB transfers
1,748.5 / 1,803.0 ms; 256 MiB transfer, no keystroke answered before the 5 s lease
expired. The shaper differs from the userspace one used for QUIC, so compare shapes,
not exact values. The QUIC rows of that run were not shaped (Lima forwards UDP around
the shaped interface) and are not results.

## Path changes and outages

[quic.log](connectivity/quic.log): the table in the report, with timestamps in
milliseconds. `attaches` counts views opened, `connects` transport connections. A step
that keeps both at their previous value was absorbed by the connection.

[iroh.log](connectivity/iroh.log): **not a valid shaper test.** Iroh selected the real
direct address it discovered (round trip 0.2 ms, no shaper delay), so the blackouts
never touched its traffic. What it does show: the selected path was direct with the
relay path held open beside it; a 45 s freeze of the client did not end the connection
(`connects=1` afterwards), unlike Quinn under the lab's settings. The keep-alive
settings were not equivalent, so that is an observation, not a comparison.

[policy.log](connectivity/policy.log): UDP dropped from the first packet (Quinn connect
fails; SSH to the same host works), revocation of a connected device, an observe-only
device, a wrong pinned host identity. The time until the blocked connect gave up was
not recorded.

[udp-blocked.log](connectivity/udp-blocked.log): a real block, nftables on the Linux
client dropping all outgoing UDP except DNS. Before connecting: Quinn failed after
10.01 s (its idle timeout was set to 10 s); Iroh with a local relay connected at once
and measured 3.9 ms keystroke p50 (n=100) on the relay path. In the middle of a live
direct Iroh connection: the next request timed out after 10 s, the view stayed attached
(`attaches=1`, `connects=1`), by 44 s after the block requests were answered over the
relay in 4.1 ms, output printed during the block was in history, and at the last status
after the block was removed the relay was still the selected path. The transcript's
later timestamps are stretched by a step that waited; only the order is reliable there.

[iroh-address-sets.log](connectivity/iroh-address-sets.log): dial success on macOS by
which addresses the ticket lists. "Loopback only" counts the first reply; later sends
on that connection fail, see
[iroh-macos-loopback-trace.log](connectivity/iroh-macos-loopback-trace.log).

## Resources

[resources.txt](resources.txt), Linux host, 30 s windows.

| Process | Resident memory | Idle CPU | Idle wake-ups |
|---|---:|---:|---:|
| Quinn gateway, no client | 9.6 MB | 0 | 0 /s |
| Quinn gateway, one idle viewer | 9.6 MB | 1.3 ms/s | 8.6 /s |
| Iroh gateway, no relay, no client | 15.5 MB | 0 | 0.3 /s |
| Iroh gateway, connected to a public relay, no client | 22.2 MB | 2.7 ms/s | 5.3 /s |
| owner (`native-host`), idle | 3.8 MB | 0 | 0.1 /s |

About half of the Quinn gateway's wake-ups with a viewer are the lab's own 250 ms
revocation poll, which a product would replace with a file watch. Client-side and macOS
figures were not taken. Bandwidth was measured as application bytes delivered, not
bytes on the wire.

## Observations that are not explained

- An Iroh gateway on macOS that had run 1 h 50 min, and had earlier served failed
  loopback attempts, stopped accepting connections. A fresh gateway from the same
  binary accepted immediately, including after one loopback attempt.
- The owner sometimes closes a call with no reply at all (seen as "failed to fill whole
  buffer" in the client). Under flood this is its full event queue; it also happened
  once on a quiet terminal.
