# Dependency analysis

Checked on 10 December 2026 against crates.io, the RustSec advisory database (1,640
advisories loaded) and each project's GitHub repository. The lab pins Rust 1.97.1.
Counts are unique crates in the normal (non-dev, non-build) dependency tree on
aarch64 macOS; the lockfile holds 392 across all platforms.

## What each build pulls in

| Build | Crates | Stripped binary (Linux aarch64) | Runtime |
|---|---:|---:|---|
| default: Unix link, SSH client, application client | 1 | 0.66 MB | none, std threads |
| `net`: gateway for SSH stdio | 12 | 0.79 MB | tokio |
| `quic`: Quinn link and gateway | 59 | 2.9 MB | tokio, rustls, ring |
| `iroh`: Iroh link and gateway | 254 | 14.7 MB | tokio, noq, rustls, relay client, DNS, HTTP |

The SSH client side adds no crate at all: it runs the system `ssh`.

## Candidates

| | Quinn | Iroh | s2n-quic | quiche |
|---|---|---|---|---|
| Version checked | quinn 0.11.12, quinn-proto 0.11.19 | iroh 1.7.0, noq 1.7.0 | 1.92.0 | 0.30.1 |
| Latest release | 30 Sep 2026 (proto) | 10 Dec 2026, the day of this study | 10 Nov 2026 | 10 Nov 2026 |
| Licence | MIT OR Apache-2.0 | MIT OR Apache-2.0 | Apache-2.0 | BSD-2-Clause |
| Minimum Rust | 1.85 | 1.89 (iroh-relay server: 1.91) | 1.88 | 1.88 |
| TLS and crypto | rustls + ring or aws-lc-rs | rustls + ring (default adds ML-KEM) | s2n-tls and aws-lc (C) | BoringSSL (C/C++) |
| Native toolchain | none with ring | none with ring | C compiler, CMake | C/C++ compiler, CMake, bindgen |
| Crates (this tree or a probe crate) | 59 | 254 | 65 | 26 |
| Async runtime | tokio (others possible) | tokio | tokio | none: bring your own I/O loop |
| NAT traversal, relays | no | yes | no | no |
| Connection migration | yes | yes, multipath | yes | yes |
| Prototyped here | yes | yes | no | no |

*Verified:* versions, licences and Rust requirements from `cargo info`; release dates,
activity and licence from the GitHub API. All five repositories had commits on the day
of the check and none is archived.

**Iroh's current architecture.** *Verified in the 1.7.0 sources and noq's README:* Iroh
1.x does not depend on Quinn or on the older `iroh-quinn` crate (still on crates.io at
0.16.1). Its QUIC is `noq` (`noq`, `noq-proto`, `noq-udp`), which began as a fork of
Quinn and is now developed separately by n0 to carry three IETF **drafts**: QUIC
Multipath, QUIC Address Discovery and NAT traversal over QUIC. Multipath and NAT
traversal are negotiated in every Iroh handshake (visible in the connection trace:
`multipath negotiated`, `n0's nat traversal negotiated`). A connection holds several
paths at once, relay and direct, and selects one; the lab's status line shows them.
Consequences: fixes in Quinn do not arrive automatically, the wire behaviour follows
drafts that can still change, and noq (462 stars, 153 open issues, against Quinn's
5,379 and 245) has one main user.

**Release cadence.** Iroh shipped 1.5.0, 1.6.0 and 1.7.0 on 19 November, 2 December and
10 December. A host tracking it re-audits a 254-crate tree every week or two.

## Advisories

`cargo audit` on the lab's lockfile: **no vulnerabilities**. One warning:
RUSTSEC-2026-0543, `chrono` unmaintained, reached only through `wmi` on Windows in
Iroh's `netwatch`. Probe crates for s2n-quic and quiche: no findings.

## Licences

Quinn tree: all MIT, Apache-2.0, ISC, BSD-3-Clause, Zlib or Unicode-3.0. Iroh tree: the
same families plus BSD-2-Clause, BSL-1.0 as an alternative, and one
CDLA-Permissive-2.0 (`webpki-roots`, a data licence for the root certificate list).
Nothing copyleft in either. A product would still need the notice files.

## Things that would bite

- **rustls deprecates its ring provider** (0.23.48: "no support for post-quantum
  algorithms"). The supported provider, aws-lc-rs, needs a C toolchain and CMake on
  every build machine. The lab uses ring with the warning silenced; a product has to
  choose between a deprecated provider and a native build dependency.
- **Raw public keys.** The Quinn link pins self-signed certificates by SHA-256. RFC 7250
  raw public keys would drop the certificate wrapper and `rcgen`; not tried.
- **Iroh defaults reach outward.** The `N0` preset publishes addresses to n0's DNS
  service and uses n0's relays. The lab uses the `Minimal` preset and explicit tickets,
  so nothing was published; relays were used only when configured.
- **s2n-quic and quiche** offer no advantage for this use that would justify a C
  toolchain. quiche also leaves the event loop, timers and socket handling to the
  caller. Neither has NAT traversal. They stay alternatives on paper.

## Platform notes

Built and run on macOS (Darwin 27.2, aarch64) and Ubuntu, Linux 6.8 (aarch64), same sources, Rust
1.97.1. The one platform-specific failure was Iroh on macOS over loopback paths (see
the [results](../results/README.md)). x86-64, Windows and musl were not built.
