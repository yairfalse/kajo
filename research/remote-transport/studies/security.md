# Security analysis

Scope: what the prototype enforces and what was observed, then what a product must add.
Transcripts are in [results/connectivity](../results/connectivity/). This is research
code: the gateway has had no fuzzing and must not face an untrusted network.

## The model in one paragraph

A transport connection proves which **device** is on the other end. It grants nothing.
The host's gateway looks the device up in a grants file and allows each operation only
if the device holds `observe`, `control` or `stop`. Control additionally needs the
owner's exclusive, expiring lease, which the gateway obtains with a capability that
never leaves the host. The local path is unchanged: same-user processes reach the
owner's private socket directly and no gateway is involved.

## What was tested

| Question | Mechanism in the lab | Observed |
|---|---|---|
| Host identity | Quinn: the client pins the SHA-256 of the host's self-signed certificate. Iroh: the endpoint id is the host's Ed25519 public key. | A client pinning a wrong fingerprint failed the handshake: "host identity mismatch". |
| Device identity | Quinn: client certificate, any key accepted at the handshake, fingerprint becomes the device name. Iroh: remote endpoint id. SSH: a label passed to the helper. | An unpaired device was closed at connect. |
| Authorization apart from authentication | Per-operation check against grants; owner capability attached by the gateway only for `control` and `stop`. | A device with only `observe` inspected and attached; its input and stop were refused: "device grant does not allow this operation". |
| Input and resize authority | The owner's lease (KNP1), unchanged. | Input without a lease, a second controller and a released lease were refused over all four transports. |
| Revocation | Grants are read per stream; each connection is re-checked every 250 ms. | Removing the grant line ended the open view within about 300 ms; every retry was refused until the line returned. |
| Early data | rustls `max_early_data_size = 0`; the Iroh gateway never accepts 0-RTT. | A resumed connection offering early data: `early_data_accepted=false`. |
| Process independence | The owner is a separate process the gateway only connects to. | After a 45 s blackout and a frozen client: same PID, shell variable intact, output produced during the outage present. |

## What the lab does not provide

- **Pairing.** Identities were copied by hand into the grants file. That is the whole
  trust decision and it has no user flow yet. Proposed: the host shows a short-lived
  one-time code together with its public key (as a QR code or a string); the device
  connects, proves the code inside the authenticated channel and presents its key; the
  person confirms the device name on the host; the code is single-use and expires in
  minutes. A password-authenticated exchange would bind the code to the handshake and
  needs a vetted library, not new cryptography.
- **Key storage.** Lab keys are 0600 files. Proposed: macOS Keychain, with the Secure
  Enclave where the key type allows it; on Linux the Secret Service where present and a
  0600 file otherwise, stated plainly as weaker. A host key that cannot be exported is
  worth more than one that can be backed up: losing it means pairing again, which is
  acceptable.
- **SSH device identity.** SSH authenticates an account. The lab's device label is an
  argument, so anyone with that account can claim any label. For a per-device grant the
  helper must be the forced command of one `authorized_keys` entry with the label fixed
  there. A general shell under the same account can read the owner capability
  regardless; "read-only over SSH" needs a restricted account.
- **Same-user trust on the host.** The gateway reads the owner capability from a
  same-user file. Any process of that user can do the same. This is the existing
  boundary of the native execution lab, not a new one.
- **Per-terminal grants, audit, rate limits.** Grants are per host. There is no log of
  who controlled what, no limit on connection attempts, streams or bytes per device
  beyond the lab's fixed caps (64 channels per multiplexed stream, 8 KiB requests,
  4 MiB frames).

## Relay trust boundary

*Inferred* from Iroh's documentation and from the fact that the QUIC handshake runs
end to end between the two endpoint keys; not independently audited here: a relay
forwards encrypted QUIC packets addressed by endpoint id and holds no session keys.

| A relay can | A relay cannot |
|---|---|
| See which endpoint ids talk, when, how much, from which IP addresses | Read or alter terminal bytes (end-to-end TLS 1.3 inside QUIC) |
| Drop, delay or throttle traffic; refuse service | Impersonate a host or device (identity is the key the peer pinned) |
| Learn that a host exists and is online | Inject input, obtain a lease, replay a request |

The public n0 relays are a third party with that metadata. Round trips through them
from this machine were 1 to 3.8 s. A self-hosted relay ran here from a single binary
(`iroh-relay --dev`, plain HTTP, development mode) and carried all traffic for the
relay-only tests; production use needs TLS and access control on it. The default Iroh
preset also publishes endpoint addresses to n0's DNS service; the lab disables that and
uses explicit tickets.

## 0-RTT and replay

TLS 1.3 early data is not forward secret and can be replayed by anyone who recorded it
(RFC 8446 section 8, RFC 9001 section 9.2). QUIC does not add replay protection; the
application must make early requests safe to repeat. For Kajo that divides cleanly:

| Operation | Replay harmless? | Early data |
|---|---|---|
| identify, inspect | yes | could be allowed |
| attach (read-only view) | yes, costs a subscriber slot | could be allowed with a limit |
| history | yes, discloses again to the same key holder | could be allowed |
| acquire, release | no: takes or drops control | never |
| input, resize, interrupt | no: repeats keystrokes | never |
| create, stop, forget | no | never |

The lab takes the simple position: early data off at both gateways. The speed it would
buy is one round trip on reconnect, small against the reattach itself. If it is ever
enabled, the gateway must tag early streams and serve only the first three rows; the
lease already limits the damage (a replayed input needs a lease that is still valid, at
most 5 s) but does not remove it. *Not run:* an actual replay of captured datagrams.
The shaper has `record` and `replay` commands for that test.

KNP1 itself has no request identifier: after a lost reply the client cannot know whether
its input arrived, and the rule stays "never resend input". Reattach asks for control
again and the person retypes.

## Remaining transport-level risks

- **Amplification and floods.** A public UDP listener answers unauthenticated packets.
  Quinn's address validation (retry tokens) was left at defaults and not tested under
  attack. Iroh puts that exposure on the relay for hosts with no open port.
- **Path facts are attacker-influenced.** Addresses and "direct or relayed" are shown,
  never trusted. Migration lets a peer change address without a new handshake; that is
  why authorization hangs on the key and not the address.
- **Idle timeout is a control-plane setting.** 30 s here. It decides how long a dead
  peer keeps a subscriber slot and how quickly a frozen laptop is noticed. The lease
  (5 s at most, no renewal in KNP1) already drops control from a vanished controller
  faster than the transport notices.
- **Post-quantum.** Iroh's default enables an ML-KEM hybrid key exchange. The Quinn
  link here used ring, which has none; aws-lc-rs would add it at the cost of a C build.
