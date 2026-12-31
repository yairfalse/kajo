# Kajo 0.3.0 / Salomoniko: one running terminal, several clients

![A large terminal prompt points into a round portrait of the actor Reuven Bar-Yotam, printed in dots, one half yellow and one half red. Beside it, a yellow half circle on blue and a red cursor.](../assets/branding/salomoniko/salomoniko.png)

**Decision proposal, not a release or a selected network stack.** The acceptance story is simple: leave a task running on an independently powered host; check it on an iPhone without taking the keyboard; dictate and deliberately submit a follow-up; reopen the same execution at the desk. Nothing keeps running on a sleeping execution host. Direct desktop shells remain the default and need none of the remote components.

## Start with what exists

Start the backbone work with [When is it the same terminal?](execution-backbone.md): ownership, operation contracts, failure traces, and the first two-client acceptance test.

Companion interaction design: [Kajo in your pocket](mobile-companion.md) · [three-screen storyboard](mobile-companion.svg).

How a phone reaches its host from any network, with no server: [Reaching your machines from anywhere](remote-access.md) (proposal).

| Evidence | What to keep | What not to assume |
|---|---|---|
| Persistent v0, `72ac9c2`: [resource contract](persistent-v0/contract.md), [owner](../Experiments/PersistentTerminal/src/lib.rs), [replica](../Experiments/PersistentTerminal/client-core/src/wire.rs) | Per-terminal PTY owner, bounded history, host/resource/incarnation handle, full grid then sequenced changes, exclusive renewable writer. | These are experimental product paths, not a tested mobile SDK. |
| Salomoniko research, `26f6e34`, branch `research/remote-transport`: `research/remote-transport/README.md` and `decisions/README.md` | One application client worked across Unix, SSH, Quinn and Iroh. Separate input from bulk: on the shaped 40 ms / 5 Mbit/s path, one stream shared with 1 MiB of bulk produced 1.71 s median echo; separate streams with 256 MiB of bulk produced 126 ms. Different workloads, not a carrier-network benchmark. | The lab uses **KNP1**, not v0's **KPT1**. Its gateway and grant tests do not establish that v0 enforces per-device grants. No real Wi-Fi-to-cellular or phone suspension test. |
| [Current client](../Experiments/PersistentTerminal/src/client.rs), `bridge` and `interactive` | The row decoder already validates before updating the view. | The presenter mixes terminal I/O, resize, lease and sequencing. The bridge consumes the owner's successful input reply without forwarding it. A phone cannot honestly label a successful socket write “sent to terminal.” |

## Ownership and the client contract

```mermaid
flowchart LR
  D[Desktop presenter] --> C[Shared Rust attachment client]
  P[iPhone: screen, keyboard, dictation draft] --> C
  C --> L[Authenticated session adapter]
  L -->|local IPC or SSH helper| O[Private host owner: PTY, state, history, lease]
  L -. optional future transport .-> G[Grant-checking gateway]
  G --> O
  O --> S[Shell or foreground application]
  D -->|ordinary local shell, unchanged| T[Direct local terminal]
```

**Host:** owns execution, authoritative cells, history, incarnation and mutation decisions. Detach, stop and forget are distinct. A remote phone never gets the host's owner secret. Host identity at the network boundary must be authenticated; a catalogue identifier is not proof of identity.

**Shared client:** takes frames from an adapter; exposes typed resources, screen changes, connection status, authority and send outcomes. No terminal device, UIKit/GTK, SSH executable, PTY allocation or host engine required. Presenters read host widths, not raw application escape sequences. Version the protocol and the platform binding separately; do not freeze a C ABI until the desktop and a second consumer exercise the same API.

**Transport:** establishes an authenticated route and opens bounded operation channels; knows nothing about terminal cells or drafts. Give interactive control, live state and bulk history separate scheduling budgets. A single-stream adapter must limit and chunk bulk or omit that capability; do not advertise independent streams it cannot supply. Control queues must not silently drop requests. On reconnect, read a fresh full snapshot before accepting deltas.

**Presentation:** opening a terminal always shows available output without acquiring control or resizing. A phone owns its draft, keyboard, dictation, selection and local viewport. Losing connectivity leaves an unsubmitted draft unsent. Do not infer agent readiness, completion or approval from screen text. A terminal may contain a shell, not an agent: make the target visible and require an explicit send.

| User action / observation | Client contract | Required host decision |
|---|---|---|
| Choose a named terminal | List/inspect; attach by fenced handle, initially observing. Present snapshot then ordered changes. | Grant observation; reject stale incarnation. No name-based substitution. |
| Type or dictate | Edit locally. Show draft even without connectivity; no network operation on transcription. | None. |
| Live terminal input | Acquire the writer lease; bind input to attachment, incarnation and request ID. | Check grant and lease; distinguish refusal, PTY acceptance and uncertain delivery. PTY acceptance is not program consumption. |
| Send a framed follow-up (optional capability) | Bind the reviewed draft to the same execution, authenticated program input target and request ID. No fallback to PTY typing. | Recheck the target and grant at submission; distinguish refusal, target acceptance and uncertainty. Acknowledging submission is not completing work. |
| Lose connection mid-send | Show “May have been sent”; keep that text separate from a fresh unsent draft. Never replay it on reconnect. | No speculative second write. No exactly-once claim or durable input queue. |
| Background / detach / reconnect | Stop renewing; release on a usable connection. Reconnect observing; a sequence gap invalidates the replica. | Expire the lease even without a disconnect notice. Host unreachable does not imply job exited. |
| Stop | Not in the first mobile workflow. Never interpret closing the app as Stop. | Separate grant and explicit operation if exposed later. |

SSH to a full Unix login authorizes much more than watching Kajo. It is useful for an already-trusted user but must not be sold as a restricted observer credential. For delegated devices, verify and enforce grants at a restricted host endpoint, check revocation on open connections, and keep owner checks in place. No arbitrary remote-command API, public listener, cloud account, new database or cross-product dependency is required by this design.

**Revocation boundary (proposed):** the gateway stops admitting operations for the revoked device, discards its queued requests and closes its channels. It asks each affected owner to invalidate that attachment's lease. The owner fences the revoked grant generation at dequeue for both pending lease acquisitions and pending mutations, invalidates the active lease, and serializes that fence with PTY writes. A queued acquisition cannot recreate a revoked writer. Report revocation *confirmed* only after every affected owner acknowledges the fence; if one is unreachable, report pending, not success. Bytes already accepted before the fence cannot be recalled. Test by delaying both input and lease acquisition across the fence: neither request may succeed afterwards, while another authorized device can still observe.

## Implementation order and proof

1. **Extract the client, not a second terminal.** Lift the validated replica and sequence checks out of the TTY loop; make the current desktop/CLI presenter use them. First vertical cut: read-only snapshot, update, disconnect and fresh reattach to the existing KPT1 host. Reject malformed updates atomically. Compare the decoded grid from both consumers at the same cut; verify PID **and private shell state** across client death.
2. **Make input truth observable.** Add a negotiated receipt-bearing operation rather than changing the meaning of legacy ACK. Fence by attachment/incarnation/request, distinguish refused-before-write from partial/unknown, cap in-flight work, keep control responsive when output floods. Old peers may observe if compatible but cannot offer confirmed mobile Send. Exercise busy writer, expired grant, stale handle, dropped ACK and bulk history under load. A duplicate must never be created by the client retrying. Decided design and its proof: [Input receipts](input-receipts.md).
3. **Prove the platform boundary before building a whole app.** Build the shared core without desktop or host dependencies; drive one native view through a narrow binding. Authenticated SSH to a provisioned host is sufficient for the first remote product test. The phone must not require a second terminal app or spawning a desktop CLI. Key storage, host-key verification, first-run onboarding, text input and accessibility belong in the mobile integration. Optional host keep-awake is separate from terminal authority. Decided design and its proof: [The platform boundary](platform-boundary.md).
4. **Earn the roaming claim.** Real iPhone, independently powered Mac/Linux host and a second authorized desktop: start at the desk, read without taking control, send dictated text, switch from Wi-Fi to cellular, lock the phone, reattach and check the same execution. Test a lost acknowledgement and a revoked device. Record visible receipt and host-side count, not just similar screenshots. If off-LAN SSH is unreachable, show that; a reconnect algorithm does not traverse NAT. Evaluate Quinn/Iroh only against that remaining gap.

**Work split:** the transport branch owns comparative networking evidence. The persistent-host branch supplies the reference execution and v0 contracts. The integration branch should own one shared client and conformance fixtures; the first mobile consumer should not fork either protocol or implement its own supervision. No changes to an external backend, Kajo publications, agent runtimes or desktop default startup are needed.
