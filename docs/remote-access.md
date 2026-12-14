# Reaching your machines from anywhere, with no server

**Proposal. Its direction was decided by Yair on 14 and 15 December 2026; nothing
below is built yet.** A shell keeps running on your own machine. From a phone or another
computer, on any network, you watch it, type into it and come back to it, and nobody
in between can read or type. No one runs a server for this and no one is paid. It is
Salomoniko step 4 ([Earn the roaming claim](salomoniko.md)) turned into how Kajo
reaches a host at all.

The acceptance story: walking across town on 5G, open Kajo on the phone, find the
session on the home machine as it is, type a command, lose the signal in a tunnel,
and be back in the same session a second after it returns. The task never stopped.

## What it must do

1. Reach a host from a phone on another network, without anyone setting up a router
   by hand where the router lets a program ask.
2. Let nobody in between read or type: encryption ends at the phone and the host.
3. Need no account with anyone. Each device and each host has its own key; pairing
   pins both.
4. Let watching never take control, and send typed input exactly once
   ([Input receipts](input-receipts.md)).
5. Cut off a lost phone from the host in under a second.
6. Lose nothing when a path fails: the work runs on the host, and the phone
   reconnects and reattaches.
7. Say exactly why a host cannot be reached, never "connecting…" forever.

It must not need: a server anyone runs, a paid service, an account, or a second app
on the phone.

## Decided (Yair, 14–15 December 2026)

1. **People and devices.** First Yair's own use, then a second person and others,
   each on their own hosts. Phones: iPhone and Android. Hosts: Mac and Linux; the
   first test host runs Fedora.
2. **The phone makes its own key,** keeps it in the Keychain (Android: encrypted with
   a Keystore key) and never exports it.
3. **The phone's key reaches only Kajo,** never a shell.
4. **The host's key is pinned** at the first connection, after the person confirms its
   fingerprint; a changed key is refused.
5. **Direct first.** The same network, then IPv6. What carries traffic where no direct
   path exists comes later, from the people's own machines (stage two below).
6. **No server run by anyone, no paid service.** The Apple Developer Program, already
   paid, is the one fee: an iPhone app needs it. Android builds can be handed over
   as files.
7. **Not chosen:**
   - Iroh, which Yair calls "a shallow solution";
   - Tailscale or any VPN as what Kajo depends on, though anyone may still route
     Kajo over their own;
   - a fork of Quinn;
   - a relay server run for Kajo.

## The shape

```
 phone / laptop                                     host (a Mac, a Linux machine)
 ┌──────────────────────┐                           ┌──────────────────────────────┐
 │ Kajo app (native UI) │                           │ kajo-host: shells, history   │
 │ Rust core + SSH      │ ── SSH, end to end ─────► │ Kajo gateway: own SSH server,│
 │ device key           │    (IPv6 / LAN / IPv4)    │ paired keys, permissions     │
 └──────────┬───────────┘                           └──────────────┬───────────────┘
            │ where is it now?               publishes where it is │
            └──────► local network (Bonjour) ◄─────────────────────┤
            └──────► BitTorrent DHT (signed, encrypted record) ◄───┘
                                          router: pinhole asked for automatically
```

Each layer does one job. Finding a host never decides whether to trust it: the
pinned keys do, on every path.

## 1. Identity

- **A host has one key.** It is the SSH host key and the host's name in the DHT.
- **Each phone or laptop has its own key,** made on the device.
- **Pairing** pins both keys and records the device's permissions: `observe`,
  `control`, `stop` (the research's grant model). Proposed flow:
  1. The host shows a QR code: its key, its address hints and a one-time code that
     expires in minutes.
  2. The phone scans it, makes its key, connects and proves the code.
  3. The host records the phone's key and its permissions.
  A short typed code covers a missing camera.
- **Another person's phone on your host** is one more paired device, for example
  with `observe` only.
- **`kajo devices`** lists paired devices and removes one; the research measured an
  open connection cut within about 300 ms.

## 2. Finding the host, with no server

- **Same network:** the host announces Kajo over Bonjour (mDNS). On iOS this needs
  the one-time Local Network permission and a usage string in the app.
- **Anywhere else:** the host publishes a small record in the BitTorrent DHT, signed
  by its key: its current IPv6 and IPv4 addresses and port. The record is encrypted
  with a key shared at pairing, so only paired devices read the addresses. The host
  republishes when an address changes and every hour. Pkarr publishes signed records
  in the DHT this way, and a Rust client exists (the `mainline` crate). Its size and
  dependencies are measured before it is added.
- **The phone remembers the last address that worked** and tries it first; a DHT
  lookup takes seconds.

## 3. Getting in, directly

- **The gateway runs its own SSH server** (proposed): one port, open only while
  remote access is on, accepting only paired keys, with nothing but Kajo behind it.
  - **Why not the system `sshd`:** a Mac needs Remote Login turned on, Fedora's
    SELinux wants key files in standard places, and it exposes a full login to
    the internet.
  - **What the gateway's server reuses:** the same `russh` library as the phone's
    client ([platform boundary](platform-boundary.md), decision 2).
- **The gateway asks the router to open that port** with PCP, NAT-PMP or UPnP: an
  IPv6 pinhole, and an IPv4 port mapping where the home has a public IPv4. It renews
  them, and on Fedora also opens the port in firewalld.
  - **Where the router refuses,** Kajo on the host says so and names the setting.
    On a FRITZ!Box, for example, that is allowing the device to open its own port
    shares.
- **The phone races the paths it knows:** the local network, the last address, IPv6
  and IPv4. It keeps the first one whose SSH handshake matches the pinned host key.

## 4. Security

- SSH end to end on every path, with no password authentication, ed25519 keys only,
  and no shell behind the gateway.
- The open port faces the internet: the gateway caps handshake attempts per address
  and blocks a noisy address for a while.
- A DHT observer learns that some key republishes a record, not where the host is or
  who uses it.
- A path is shown to the person (local, IPv6, IPv4) and never used for a security
  decision.

## 5. Sessions on top

Kajo's own protocol runs inside the SSH channel.

- **Bulk output goes in small chunks** interleaved with input. On one TCP stream the
  research measured a keystroke waiting 1.7 s behind 1 MiB of output.
- **Typing is exactly once,** by the input receipts.
- **Every reconnect reattaches.** A change of network is a reconnect, with a fresh
  lookup if the address changed. Under stage two it is no reconnect at all.
- **iOS closes an app's connections soon after it leaves the screen.** Returning
  reconnects; nothing on the host notices.

## What reaches what

| Phone → host | Reachable |
|---|---|
| Same network | Yes |
| Cellular (usually IPv6) → host with IPv6 | Yes, once the pinhole is open |
| IPv4-only Wi-Fi → host with a public IPv4 | Yes, once the port mapping is open |
| IPv4-only Wi-Fi → host with only IPv6, or behind carrier NAT ("DS-Lite") | No, until stage two finds a member reachable from both |
| Push alerts ("a task needs you") | No: Apple and Google deliver pushes only from a server |

For the "No" rows the app names the cause. Anyone may add their own route, such as
a VPN into their home router or Tailscale's personal plan, and Kajo works over it,
because it is plain SSH.

## Stage two: the mesh

Proposed, after the direct path is proven. Kajo gets its own small layer in which a
device's key is its address.

- **Sessions belong to keys, not addresses.** A move from 5G to Wi-Fi is a new return
  address for the same session, as in WireGuard and Mosh. Nothing reconnects.
- **The people's own reachable machines are the infrastructure.** A member reachable
  by both sides introduces two devices so they connect directly. As a last resort,
  and only if its owner opts in, it relays their traffic, which it cannot read.
- **UDP first, TCP on port 443 where UDP is blocked.**
- **Typing shows at once,** with local echo as in Mosh, on top of the phone's draft.
- **No home-made cryptography:** the Noise protocol through a vetted library, as
  WireGuard uses it, or WireGuard itself (`boringtun`). It is measured and reviewed
  before anything lands; the transport research's first decision says Kajo must not
  implement cryptography.
- **On iOS it lives inside the app,** as the app's own UDP sockets. No VPN profile is
  needed, because it carries only Kajo.

It replaces SSH over one TCP connection as what carries bytes, behind the transport
seam the research kept ("open a bidirectional byte stream, close it, tell me when it
died"). Pairing, keys, permissions and receipts above it do not change.

Its limit: a member helps only if both sides can reach it. If every machine in the
mesh is behind IPv6-only or carrier NAT, an IPv4-only network still reaches none of
them.

## Slices, each with its proof

| Slice | Done when |
|---|---|
| 1. The gateway's SSH server; "add a machine" by address in the phone app; iPhone to the Fedora host over IPv6 | The self-test passes on a real iPhone against that host, and a walk from Wi-Fi to cellular is recorded with its receipts and the host's own counts |
| 2. Pairing by QR code, permissions, `kajo devices` | A revoked phone is cut off in under a second; an unpaired one is refused at connect |
| 3. Bonjour, DHT records, remembered addresses, path racing | The phone finds the host after its address changes, with no address typed in |
| 4. Automatic pinholes and the host's reachability report | Remote access turned on in Kajo opens the router where it allows, and says exactly what is missing where it does not |
| 5. Android on the same core | The same self-test passes on an Android phone |
| 6. A second person | TestFlight or an Android build; a week of use on that person's own host |
| 7. The mesh | A session survives a switch from Wi-Fi to cellular without a reconnect |

## Open questions

- The gateway's own SSH server versus the system `sshd` (proposed above, not yet
  decided).
- The DHT client's size and dependencies, and how often a lookup fails in practice.
- How many home routers grant a PCP or UPnP pinhole, tested on the routers at hand.
- Noise or WireGuard for stage two.
- Whether alerts matter enough for the first release to someone else, given that
  only a server can send a push.

## Sources

- Transport research, 10 December 2026: branch `research/remote-transport`,
  `research/remote-transport/decisions/README.md`. It covers:
  - the transport seam and the host-side gateway;
  - one stream per kind of operation;
  - device keys pinned at pairing, with no certificate authority;
  - network code in an optional component;
  - why Quinn needs a reachable UDP port, and what Iroh cost in the lab.
- [The platform boundary](platform-boundary.md): one Rust core, an SSH client inside
  the app.
- [Input receipts](input-receipts.md) and [Kajo in your pocket](mobile-companion.md).
- Rex's [remote access](https://www.superlogical.com/rex/docs/linux/remote-access),
  read on 15 December 2026:
  - SSH recommended, or Tailscale built into its server;
  - no relay or cloud of its own;
  - callers trusted by how they connect.
- [Pkarr](https://github.com/pubky/pkarr): signed records in the BitTorrent DHT.
