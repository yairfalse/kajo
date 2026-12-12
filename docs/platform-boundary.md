# The platform boundary: one client core, any screen

**Kajo 0.3.0 / Salomoniko step 3 · decided 12 December 2026. Built so far: the client core is a crate of its own, the binding exists, and a small Mac app drives it in a self-test ([evidence](persistent-v0/validation.md#client-core), [binding](persistent-v0/validation.md#binding), [Mac app](persistent-v0/validation.md#mac-app)), the binding reaches a host over SSH in its own process ([SSH route](persistent-v0/validation.md#ssh-route)), and the Mac app does too, measured once across the VM boundary ([Mac app over SSH](persistent-v0/validation.md#mac-app-over-ssh)). After a cut the app reconnects observing and sends nothing again (promise 3): at both cut points nothing it sends afterwards is written, and a resend that retakes control is caught at the first; not after a silent loss, which its self-test reports as a timeout. The Mac app paints the host's screen in Kajo Ink with a painter an iPhone app can share, a whole 80 × 24 screen of letters in about 1.6 ms on this Mac ([painting](persistent-v0/validation.md#painting-the-screen)). Step 4 has begun: the same self-test runs in an iPhone app in the iOS simulator, over SSH, and paints the host's screen on the simulated iPhone ([phone app](persistent-v0/validation.md#the-phone-app)).** Step 3 of [Salomoniko](salomoniko.md#implementation-order-and-proof) is "Prove the platform boundary before building a whole app": build the shared core without desktop or host dependencies, drive one native view through a narrow binding, and reach a provisioned host over authenticated SSH. This page proposes how; Yair decided the three questions at the end on 12 December 2026.

## Before step 3

As it stood when this was decided, on 12 December 2026:

- **The client core exists, inside the host's crate.** `view.rs` (the replica: snapshot, ordered updates, loss), `submit.rs` (the composer and its receipts), `protocol.rs` and `wire.rs` come to about 1,100 lines in [`Experiments/PersistentTerminal`](../Experiments/PersistentTerminal/src). They do no input or output of their own: frames go in, typed state comes out, and the composer returns the bytes to send. Apart from one error helper they use only the standard library. They are compiled into `kajo-host`, together with the owner, the relay, the terminal presenter and the CLI.
- **Remote access works through the system `ssh`.** `kajo terminal --ssh ALIAS` runs `/usr/bin/ssh`, which starts the host's relay (`kajo-host rpc`); the relay speaks the same frames over its standard input and output. Reconnecting to the same Linux shell over it was measured ([validation](persistent-v0/validation.md), [log](persistent-v0/results/ssh-final.log)). An iPhone app cannot start a program, so it cannot use this route.
- **No native view uses the core.** Kajo.app talks to Rust through one C function, `kajo_call(json) -> json` ([`rust/bridge.rs`](../rust/bridge.rs)); it has no persistent terminals.
- **This Mac has the Command Line Tools, not Xcode.** It builds Kajo.app with `swiftc`, but it has no iOS SDK, so it cannot build or run an iOS app. Rust can type-check code for iOS without it: on 12 December the four core files, copied into a scratch crate with a one-line stand-in for the error helper, type-checked for `aarch64-apple-ios` with no dependencies (the target is now installed for the pinned toolchain).

## The promise

At the end of step 3 a native app on the Mac:

1. opens a terminal on a remote host over SSH, observing, and shows the same text as `kajo terminal watch` at the same host sequence;
2. takes control, submits text, and shows the receipt: written, refused, busy or the other [receipt states](input-receipts.md#the-promise);
3. when the connection is cut during a submission, shows "may have been sent", reconnects observing, and sends nothing again;
4. does all of it in its own process: it starts no other program, and nothing in the client core touches a terminal device, a process, the screen toolkit or the network.

The same core then needs only a different screen, and a different SSH key store, to run on a phone. Step 4 tries that on a real iPhone.

## Shape

| Part | Owns | Must not |
|---|---|---|
| **Client core** (a crate of its own) | The replica, the composer, the frame codec and the attachment generation; turns frames into state and intents into frames. | Do input or output; know about SSH, sockets, processes, terminal devices, AppKit, UIKit or GTK. |
| **Connection** (one per route) | Reaching the host and carrying frames both ways: a local socket, the system `ssh` for the CLI, an in-process SSH client for apps. Host-key check and key loading. | Know about cells, drafts or receipts. |
| **Binding** (a few C functions) | Open, act, wait for the next event, close, free, in JSON ([header](../Experiments/PersistentTerminal/client-binding/include/kajo_client.h)). Events carry owned copies: the latest whole screen with widths, the role, receipts, refusals, disconnection. Results from a superseded attachment are dropped by the core. Built: it reaches the relay through two descriptors the app or a test hands over, or, with its `ssh` feature, over SSH itself. | Hand the app file descriptors, owner secrets or callbacks into a screen that may be gone. Be frozen: per Salomoniko, no stable C ABI until a second consumer uses the same API. |
| **Native view** | Drawing, the local draft, keys, and lifecycle. | Decide anything the core decides. |

The CLI's `watch` and `send` and the terminal presenter move onto the core crate too, so there is one core and the existing tests keep guarding it.

## Proof before any phone

**Build checks, in the gate:**
1. The core crate depends on nothing but the standard library, and type-checks for `aarch64-apple-ios`.
2. With the CLI and presenter on the core crate, every existing unit and lifecycle test passes unchanged.

**On a real host:**
3. Through the binding alone, driven from a test: the same text and widths as `watch` at the same sequence; a submission and its receipt; a result from a superseded attachment ignored (this last one waits for reattaching within a session, which is not built).
4. The native app, in a self-test mode like Kajo's `--*-probe` runs (no person needed): observe, take control, submit, see the receipt, release. Locally, then over SSH to the Linux VM.
5. Cut the SSH connection at two points the test controls: before the host takes the submission, and after the host has written it but before the receipt reaches the app. Both times the app shows "may have been sent", reconnects observing and sends nothing again; the host's `submitted=` count grew by 0 and by *n* respectively.
6. The app's binary imports no process-starting functions (`posix_spawn`, `fork`, `exec*`), checked with `nm`.

## Out of scope for step 3

- An iPhone or Simulator build (needs Xcode), the device itself, and the Apple Developer account: step 4.
- The phone's own work: Keychain, first-run setup, dictation, accessibility, background and lock behaviour.
- Return records, delegated grants and revocation, keeping the host awake, QUIC and Iroh.
- Shipping any of this in Kajo.app.

## Decisions (Yair, 12 December 2026)

1. **The first native view: a small Mac app of its own, under `Experiments/`.** Built with `swiftc` like Kajo.app, linked to the core through the binding, shipped nowhere. It calls Rust the way an iPhone app would, and Kajo.app stays untouched. Not chosen: a window inside Kajo.app (puts unshipped code into the installed app); an iOS Simulator app (needs Xcode first).
2. **How an app reaches the host: an SSH client inside the app, written in Rust, as an optional connection crate beside the core.** One implementation for iPhone and later Android; the core stays free of it. Its dependencies (most likely the `russh` crate) are measured and listed (count, size, licences, advisories) in the pull request that adds them, before anything lands. For step 3 it uses a dedicated test key and a host key pinned in advance; no agent forwarding. Not chosen: SwiftNIO SSH (Apple only); the system `ssh` (leaves point 4 of the promise unproven).
3. **Where the core lives: its own crate in `Experiments/`, which `kajo-host` uses by path.** The compiler enforces the boundary: the core cannot reach the owner, the relay or the presenter. Not chosen: a module kept apart by review only.

**Only Yair can do:** install Xcode on this Mac, needed for step 4; nothing else is needed for step 3.
