# Reaching your machines from anywhere, with no server

> **Partly withdrawn, 29 December 2026.** Kajo does not build the network. The person supplies a
> reachable address, by a local network, a VPN of their own or any other way, and Kajo opens an
> SSH session to it. Finding a host over the public DHT (section 2), asking routers for pinholes
> (section 3) and the mesh (stage two) will not be built. Why: an iPhone reached a Linux host through a VPN
> its owner already ran, so the network was not what was missing. Keys, pinning, the Kajo-only
> key, receipts and reattaching stand. See
> [the decisions](../research/distributed-workbench/decisions.md).

**Proposal. Its direction was decided by Yair on 14 and 15 December 2026.** What exists
today: `kajo-host` with its [input receipts](input-receipts.md), the SSH client inside
the app and the phone app in the iOS Simulator ([platform boundary](platform-boundary.md)).
Nothing else below is built. A shell keeps
running on your own machine. From a phone or another computer, on any network, you
watch it, type into it and come back to it, and nobody in between can read or type.
No one runs a server for this and no one is paid. It is Salomoniko step 4
([Earn the roaming claim](salomoniko.md)) turned into how Kajo reaches a host at all.

The acceptance story: walking across town on 5G, open Kajo on the phone, find the
session on the home machine as it is, type a command, lose the signal in a tunnel,
and be back in the same session a second after it returns. The task never stopped.

## What it must do

1. Reach a host from a phone on another network, without anyone setting up a router
   by hand where the router lets a program ask.
2. Let nobody in between read or type: encryption ends at the phone and the host.
3. Need no account with anyone. Each device and each host has its own key; pairing
   pins both.
4. Let watching never take control, and never send a submission twice. When no
   receipt arrives, the phone says "may have been sent" and never resends it
   ([Input receipts](input-receipts.md)).
5. Cut off a lost phone from the host in under a second.
6. Lose nothing when a path fails: the work runs on the host, and the phone
   reconnects and reattaches.
7. Say why a host cannot be reached as far as the phone can tell, never "connecting…"
   forever. (iOS has documented no way to read whether its Local Network permission
   was granted, so on the same network the cause may only be suggested; to be
   checked on the current iOS.)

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
   fingerprint; a changed key is refused. (With the pairing proposed below, scanning
   the host's code is that confirmation.)
5. **Direct first.** The same network, then IPv6. What carries traffic where no direct
   path exists comes later, from the people's own machines (stage two below).
6. **No server run by anyone, no paid service.** The Apple Developer Program, already
   paid, is the one fee an iPhone app needs. Android builds can be handed over as
   files, subject to Google's developer verification for apps installed outside the
   Play Store (not checked yet).
7. **Not chosen:**
   - Iroh, which Yair calls "a shallow solution". In the research's lab it brought
     254 crates and a release every few days, and showed a send failure on macOS
     loopback, unreliable dialing with a VPN address present, one unexplained stall
     after long uptime and a stall of more than 10 s when UDP was blocked
     mid-connection;
   - Tailscale or any VPN as what Kajo depends on, though anyone may still route
     Kajo over their own;
   - a fork of Quinn;
   - a relay server run for Kajo.

## The shape

```
 phone / laptop                                     host (a Mac, a Linux machine)
 ┌──────────────────────┐                           ┌──────────────────────────────┐
 │ Kajo app (native UI) │                           │ kajo-host: shells, history   │
 │ Rust core + SSH      │ ── SSH, end to end ─────► │ SSH server: paired keys,     │
 │ device key           │    (IPv6 / LAN / IPv4)    │ Kajo only                    │
 └──────────┬───────────┘                           └──────────────┬───────────────┘
            │ where is it now?               publishes where it is │
            └──────► local network (Bonjour) ◄─────────────────────┤
            └──────► BitTorrent DHT (signed, sealed record) ◄──────┘
                                          router: pinhole asked for automatically
```

Each layer does one job. Finding a host never decides whether to trust it: the
pinned keys do, on every path.

## 1. Identity and pairing

- **A host has an SSH host key,** pinned by its devices, and a separate **discovery
  key** that names its DHT record. Keeping them apart stops anyone who connects to
  the host's port from linking it to the record, and lets the discovery key rotate.
  How paired devices learn a rotated key is open.
- **Each phone or laptop has its own key,** made on the device.
- **Pairing** pins both keys and records the device's permissions: `observe`,
  `control`, `stop` (the research's grant model). Proposed flow:
  1. On the host, the person opens a pairing window. Kajo makes a one-time key and
     shows a QR code with the host key, the address hints, the discovery key's
     public half and that one-time key, valid for a few minutes.
  2. During that window only, the host accepts the one-time key, for the pairing
     command and nothing else (with OpenSSH, a temporary `authorized_keys` line
     restricted to it). The phone scans the code, makes its own key, connects with
     the one-time key and hands over its public key.
  3. The host shows the new device and its permissions, and the person confirms.
     The host records the phone's key, removes the one-time key, and the window
     closes.

  Anyone who sees the code during the window could pair, which is why the host asks.
  Pairing without a camera is open.
- **Another person's phone on your host** is one more paired device, for example
  with `observe` only.
- **`kajo devices`** lists paired devices and removes one. A removed phone's key is
  refused at once. Its open connection is cut: the research's lab gateway (Quinn,
  on one machine, polling every 250 ms) did this within about 300 ms. It also stops
  receiving the host's address records (below).

## 2. Finding the host, with no server

- **Same network:** the host announces Kajo over Bonjour (mDNS). An iOS app that
  browses for it declares the service in `NSBonjourServices` and a Local Network
  usage string, and the person allows it once.
- **Anywhere else:** the host publishes a small record in the BitTorrent DHT under its
  discovery key. The record holds its current IPv6 and IPv4 addresses and port,
  sealed separately to each paired device's key, so only paired devices read them
  and a removed device reads no later record. Device keys are ed25519 signing keys,
  so sealing needs an X25519 key: converted, or a second key handed over at pairing.
  A DHT record holds at most 1,000
  bytes (BEP 44), enough for a handful of devices; beyond that, one shared key
  that changes when a device is removed.
  - **When it publishes:** when an address changes, and every hour.
  - **Prior art:** Pkarr publishes signed, public records in the DHT; its Rust client
    `pkarr` uses the `mainline` DHT library. Both are measured before anything is
    added.
- **What the DHT does not hide:**
  - the DHT nodes the host publishes to see its IP address and its discovery key;
  - the nodes a phone asks see the phone's IP address;
  - hourly republishing shows when the host is up;
  - the record's size shows roughly how many devices are paired.

  Sealing the record keeps the addresses out of what is stored and the paired
  devices out of it, not the host's own address out of the nodes it talks to.
  Rotating the discovery key limits how long anyone can link records.
- **`mainline` speaks IPv4 only:** it does not implement the IPv6 DHT. Whether a phone
  on IPv6-only cellular reaches it through its carrier's IPv4 translation is to be
  tested.
- **The phone remembers the last address that worked** and tries it first; a DHT
  lookup takes seconds.

## 3. Getting in, directly

- **The SSH server on the host** is open: see the open questions. The leaning is
  OpenSSH: no new listening program and decades of exposure on the internet. On a
  Mac that needs Remote Login turned on; on Fedora, SELinux expects
  `authorized_keys` in its standard place. With OpenSSH:
  - **One line per device** in `authorized_keys`, such as
    `restrict,command="kajo-host rpc --device <id>"`, so the host knows which device
    connected and applies its permissions.
  - **Removing a device** removes its line, closes that device's SSH connection (its
    `sshd` process, not only the command under it), and `kajo-host` refuses the
    removed device on every request. `sshd` keeps an authenticated connection after
    its key is gone, and that connection can open further sessions.
  - **Before any port is opened,** Kajo checks that no account on the machine can log
    in with a password or keyboard-interactive: the server's effective settings for
    each account that can log in (`sshd -T -C user=…,addr=…`, which applies `Match`
    rules), not only the global ones. It refuses otherwise, and checks again when
    the settings change. The restricted line limits the phone's key, not the
    machine's other logins. The settings on disk may also differ from what the
    running server loaded. Whether that check can be made complete is open.
- **Kajo asks the router to open the SSH port:** an IPv6 pinhole with PCP or UPnP
  IGD:2 (its IPv6 firewall service), an IPv4 mapping with PCP, NAT-PMP or UPnP where
  the home has a public IPv4. It renews them, and on Fedora also opens the port in
  firewalld.
  - **Where the router refuses,** Kajo on the host says so and names what to allow:
    letting that device open its own port forwarding.
- **The phone races the paths it knows:** the local network, the last address, IPv6
  and IPv4. It keeps the first one whose SSH handshake matches the pinned host key.

## 4. Security

- SSH end to end on every path, keys only, no password authentication, and the
  phone's key restricted to Kajo.
- **A direct path means an SSH port reachable from the internet.** That goes beyond
  [Salomoniko](salomoniko.md), whose design required no public listener; it is what
  a direct path without hole punching costs. Limit handshake attempts per IPv4 address
  and per IPv6 /64, and block a noisy one for a while.
- A path is shown to the person (local, IPv6, IPv4) and never used for a security
  decision.
- What the DHT reveals is listed above.

## 5. Sessions on top

Kajo's own protocol runs inside the SSH channel.

- **Bulk output is limited and chunked** and interleaved with input, as the research
  proposes for SSH: on one stream input waits behind whatever is queued. On a link
  shaped to 40 ms and 5 Mbit/s it measured 1.7 s behind 1 MiB of bulk transfer;
  the queue was in the network, so chunking alone does not bound the wait.
- **A submission is never sent twice,** by the input receipts.
- **Every reconnect reattaches.** A change of network is a reconnect, with a fresh
  lookup if the address changed.
- **iOS closes an app's connections soon after it leaves the screen.** The task keeps
  running on the host; the phone's control lease expires there, and returning
  reconnects and attaches again.

## What reaches what

| Phone → host | Reachable |
|---|---|
| Same network | Yes |
| Cellular (usually IPv6) → host with IPv6 | Yes, once the pinhole is open |
| IPv4-only Wi-Fi → host with a public IPv4 | Yes, once the port mapping is open |
| IPv4-only Wi-Fi → host with only IPv6, or behind carrier NAT (such as DS-Lite) | No, until stage two finds a member reachable from both |
| Cellular without IPv6 → host behind carrier NAT | No, the same |
| Push alerts ("a task needs you") | Only from a host holding Apple's or Google's push credential, which cannot go onto other people's hosts: none for others |

For the "No" rows the app names the cause. Anyone may add their own route, such as
a VPN into their home router or Tailscale's personal plan, and Kajo works over it,
because it is plain SSH.

## Stage two: the mesh

Proposed, after the direct path is proven, and not yet weighed against what it costs.
Kajo gets its own small layer in which a device's key is its address.

- **Sessions belong to keys, not addresses.** A move from 5G to Wi-Fi is a new return
  address for the same session, as in WireGuard and Mosh, while the app is on screen.
  iOS stops a suspended app's sockets, so leaving the app still ends in a reconnect.
- **The people's own reachable machines are the infrastructure.** A member reachable
  by both sides introduces two devices so they connect directly. As a last resort,
  and only if its owner opts in, it relays their traffic, which it cannot read.
- **UDP first, TCP on port 443 where UDP is blocked.**
- **Typing shows at once,** with local echo as in Mosh, on top of the phone's draft.

**What it would take, honestly:**
- **A protocol to design:** reliable delivery, NAT traversal and relaying on top of
  Noise. Iroh solves the same problem with QUIC and TLS 1.3. The differences
  proposed here are a scope of
  only Kajo's traffic, members instead of third-party relays, and a small dependency
  budget, which the design still has to prove.
- **It conflicts with the research's first decision as it stands.** That decision
  (proposed, not decided) says Kajo must implement neither QUIC nor cryptography.
  Building on a vetted Noise library (`snow`) without inventing cryptography would
  need that decision revisited.
- **WireGuard itself (`boringtun`) carries IP packets,** so inside an app it needs a
  TCP/IP stack in the app as well.
- **On iOS it lives inside the app,** as the app's own UDP sockets. No VPN profile is
  needed, because it carries only Kajo.

It would replace SSH over one TCP connection as what carries bytes, behind the
transport seam the research kept ("open a bidirectional byte stream, close it, tell
me when it died"). Pairing, keys, permissions and receipts above it do not change.

Its limit: a member helps only if both sides can reach it. If every machine in the
mesh is behind IPv6-only or carrier NAT, an IPv4-only network still reaches none of
them.

## Slices, each with its proof

| Slice | Done when |
|---|---|
| 1. The host's SSH server with the Kajo-only key; "add a machine" by address in the phone app; iPhone to the Fedora host over IPv6 | The self-test passes on a real iPhone against that host, and a walk from Wi-Fi to cellular is recorded with its receipts and the host's own counts |
| 2. Pairing by QR code, permissions, `kajo devices` | A removed phone is cut off in under a second; an unpaired one is refused outside a pairing window |
| 3. Bonjour, DHT records, remembered addresses, path racing | The phone finds the host after its address changes, with no address typed in |
| 4. Automatic pinholes and the host's reachability report | Remote access turned on in Kajo opens the router where it allows, and says exactly what is missing where it does not |
| 5. Android on the same core | The same self-test passes on an Android phone |
| 6. A second person | TestFlight or an Android build; a week of use on that person's own host |
| 7. The mesh, if its cost is accepted | A session survives a switch from Wi-Fi to cellular without a reconnect while the app is on screen |

## Open questions

- **The host's SSH server: OpenSSH or Kajo's own.**
  - **OpenSSH** with the restricted key line: decades of exposure and no new listening
    program; the research proposes SSH first because it "needs no new listener". On a Mac
    it needs Remote Login, and on Fedora SELinux's file rules. It is the machine's
    whole login service that then faces the internet, keys only.
  - **Kajo's own server** on `russh`: one port only while remote access is on, the same
    on both systems, nothing but Kajo behind it, and permissions held where they are
    decided. But it is a listener of Kajo's own to keep safe, and `russh`'s server
    side has far less exposure than OpenSSH. The `russh` client alone brought 74
    crates (`client-ssh`).
- **OpenSSH's settings:** whether Kajo can prove that no account accepts a password,
  given `Match` rules by address, group and user. If it cannot, that argues for
  Kajo's own server.
- **The discovery key:** how devices learn a rotated one, and what a device that was
  offline during a rotation does.
- **The DHT client:** its size and dependencies, IPv4-only reach from IPv6-only phones,
  and how often a lookup fails in practice.
- **Router support:** how many home routers grant a PCP or UPnP pinhole, tested on the
  routers at hand.
- **Stage two:** whether to build it at all, and on Noise or WireGuard.
- **Alerts:** whether they matter for the first release to someone else, given the
  push credential limit.
- **Android sideloading** under Google's developer verification.

## Sources

- **Transport research, 10 December 2026:** branch `research/remote-transport`,
  `research/remote-transport/decisions/README.md` and `results/README.md`. The branch
  is not on the public remote yet, as for [Salomoniko](salomoniko.md). It covers:
  - the transport seam and the host-side gateway;
  - one stream per kind of operation;
  - device keys pinned at pairing, with no certificate authority;
  - network code in an optional component;
  - why Quinn needs a reachable UDP port, and what Iroh cost in the lab.
- [The platform boundary](platform-boundary.md): one Rust core, an SSH client inside
  the app.
- [Input receipts](input-receipts.md) and [Kajo in your pocket](mobile-companion.md).
- **Rex's [remote access](https://www.superlogical.com/rex/docs/linux/remote-access),**
  read on 15 December 2026:
  - SSH recommended, or Tailscale built into its server;
  - no relay or cloud of its own;
  - callers trusted by how they connect.
- [Pkarr](https://github.com/pubky/pkarr): signed records in the BitTorrent DHT, over
  the [`mainline`](https://github.com/pubky/mainline) library.
