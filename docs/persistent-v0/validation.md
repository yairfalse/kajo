# Evidence and release gates

**Measured** means the linked fixture ran. **Verified** refers to source or a test assertion. **Inferred** is a consequence of the ownership model, not a device test. **Unknown** is not a pass. The base app is Kajo 0.2.0, commit 5d926a7; the native research baseline is e6e0202. Tested 2026-12-10, Apple M4 Pro, macOS 27.2.1 arm64, rustc 1.97.1. Linux: Ubuntu 24.04.5 aarch64, kernel 6.8.0-151-generic, four Lima vCPUs, VTE GTK4 0.76.0, tmux 3.4. These are not independent power domains.

| Assertion | Evidence | What it does not establish |
|---|---|---|
| Measured: close/kill and reopen a real Kajo app; same shell with no attached client in between | [rebuilt macOS app](results/mac-app-final.log), [installed macOS app](results/mac-desktop.log), [Linux desktop](results/linux-app.log) | App-process tests, not physical keyboard-to-photon or cross-device tests. |
| Measured: kill the SSH transport, wait at zero attachments, reconnect to the same Linux shell; its private variable and background progress survived | [final SSH run](results/ssh-final.log), [driver](../../Experiments/PersistentTerminal/validation/remote.rs) | Not laptop power loss, VM restart, or a second independently authorized machine. |
| Measured: two attachments, controller conflict/release/acquire, observer cannot write/resize, real PTY sizes, original modified Vim buffer and private application variable, explicit stop/reap/remove; lost owner stays unknown, stale request rejected | [Mac](results/mac-review-fixes.log), [Linux](results/linux-review-fixes.log) (12 unit and 12 lifecycle tests each, on the code as it is now), [assertions](../../Experiments/PersistentTerminal/tests/lifecycle.rs) | No checkpoint, arbitrary process recovery, authenticated multi-tenant isolation, or guarantee about disowned descendants. |
| Measured: signed-out Codex kept its PID and start time | [macOS smoke](results/mac-test.log) | No real account, prompt, old transcript, API call or real agent task. The log is from an earlier revision. The test is now ignored unless `KPT_SIGNED_OUT_CODEX` is set and it is run with `--ignored`, and it fails if the binary is missing; the current logs show it as ignored, not passed. |
| Measured: composed é and application-mode Up arrive as c3 a9 1b 4f 41 inside the real hosted job | [GTK input fixture](results/ime.raw); [driver](../../Experiments/PersistentTerminal/validation/xframe.rs) | GTK simple composition, not Japanese/Chinese candidate windows, VoiceOver, AT-SPI or a physical keyboard. |
| Verified: wide graphemes have explicit continuations; history excludes those continuations; control text and duplicate/partial screen rows are rejected; real project/Return bridge works | [host unit tests](../../Experiments/PersistentTerminal/src/main.rs), [live contract](../../sykli-persistent.json) | Not proof of glyph fallback/emoji/ligature fidelity for all fonts. |
| Measured: Linux existing graphical probes | [first run](results/baseline-linux.log), [repeat](results/linux-wm-gate.log) | Initial Xvfb run timed out in two focus-dependent tests; repeat passed all five. A display setup warning prevents attributing the pass to the attempted window manager. |
| Measured: macOS existing desktop, terminal, workspace and repository probes passed; existing shortcut probe failed | [probe extract](results/mac-graphical.log) | ⌘J timed out with the probe reporting no active key window, including a Launch Services retry. The app and shortcut implementation were not changed. This gate remains **open**. |

## Fixes after the review of pull request 46

Each row is a test that failed before its fix, and fails again when the fix is taken out (checked once for the rows marked *). Logs: [macOS](results/mac-review-fixes.log), [Linux](results/linux-review-fixes.log).

| Assertion | Test | What it does not establish |
|---|---|---|
| Verified*: the owner itself refuses a missing or wrong owner key, a wrong lease token, an expired lease and a stale incarnation; expiry alone frees control | `the_owner_itself_refuses_…` talks to the owner's socket directly, past the bridge and the catalogue | Same-user processes can still read the owner key file; that boundary is by design. |
| Verified*: a full control queue answers "owner busy; nothing was done; retry" | unit test `control_queue::…` | How often the queue fills on a given machine. |
| Measured: 1,600 inspections from four callers during `yes` all got a reply, an interrupt reached the program, and stop succeeded | `control_calls_are_answered_while_output_floods` | The unfixed owner also passed this on macOS: its output batching hid the dropped call. The unit test above is the proof of the fix. |
| Verified: a write larger than the terminal's buffer completes when the program reads; one nobody reads fails with the byte count delivered | unit tests `io::writes::…` on a pipe | Behaviour of a real PTY under a paste is inferred from these, not measured. |
| Measured*: Stop ends a background job of the session and attached viewers receive an explicit end | `stop_ends_background_jobs_…` | A process that left the session (setsid, daemonised) is still not ended. |
| Measured: a shell that exited while a job holds the terminal can be stopped and removed. On Linux the reply says the holder was not signalled; on macOS the terminal had already closed | `a_shell_that_exited_…`, see the "stop after the shell exited" line in each log | The holder stays alive on Linux; it loses its terminal. |
| Measured: directories left by an interrupted create or remove are swept on the next create; a partial list exits 4 until then | `leftovers_of_an_interrupted_…` | A leftover holding anything unexpected is not deleted. |
| Verified: a result position that is an option or carries control characters is refused before the CLI runs | `a_result_position_cannot_…` | |
| Measured: Stop straight after a normal `exit` replies "reaped" five times out of five, never that something holds the terminal | `stop_right_after_a_normal_exit_…` | The race it guards (an end of stream still queued) was not reproduced on the code before the guard. |
| Verified by reading only: a background job owned by another user is reported as not signalled and does not fail Stop | [io.rs](../../Experiments/PersistentTerminal/src/io.rs) `stop_groups` | Not run: it needs a second user or root. |
| Measured: after its owner is killed, the shell is hung up by the kernel and the catalogue reports unknown | `owner_crash_is_unknown_…` | |

Still open from that review: the `kajo terminal` commands stay in the shipped CLI (a product decision, not changed here); `xframe.rs` and `snapshot-frame.rs` are format-checked but not compiled by the gate; four waits in the older lifecycle tests are still fixed sleeps; the listener's refusal past 16 connections has no test; a process that changes group after the last session scan survives Stop.

## Two clients, one host

The first proof cases of [When is it the same terminal?](../execution-backbone.md#first-proof-before-a-new-interface) on macOS arm64 with the pinned engine. Two of them ran against a real owner through headless `watch` clients; the third, incomplete or late state, is checked by unit tests only. The TTY presenter uses the same core, but no test compares what it shows. Log of three consecutive runs, and of the runs that found the Stop failure: [mac-two-clients.log](results/mac-two-clients.log).

Each of these checks was broken on purpose, one at a time, and its test failed: the gap check; refusing frames from a retired attachment; a first frame that is not a screen; the end rule; retiring an attachment lost before its first screen; a reattach laid over the old grid; answering live before the relay acknowledges the attachment; the relay passing on a known end first when it did so before reading the view in a thread (five runs of five failed without it); the width expectation; the fixture's last line. The tests for the error rule, the quiet period, an end's own sequence, keeping the screen at a target reached before the acknowledgement, filtering the host's text and the Stop fix failed before their code changed. The output of these deliberate breaks was not logged; only the runs in the log were. One check was taken out without a test failing: the relay now reads the view while it asks the owner's status, and the end arrives during that call, so the order test passes even without the relay's wait for it. The wait makes the order a guarantee; no test forces the slow path.

| Case | Test | What it does not establish |
|---|---|---|
| Measured: same execution with zero clients. A writer sets a random unexported variable; it and a headless client close; after zero attachments both reattach; the same shell PID answers with the same value, and the variable was never exported. After stop and remove, a replacement with the same name gets a new handle. The old handle names the removed resource, so the catalogue refuses it before any owner is reached: it cannot attach, and watching it reports unavailable with the reason. The replacement shows no attachment, controller or output change from those attempts. | `the_same_execution_survives_zero_clients_…` | No restart, sleep or second machine. The owner's own incarnation fence is not exercised here; `the_owner_itself_refuses_…` covers it. |
| Measured: same view at the same host sequence. Two headless clients attach before the fixture and stop once the stream has been quiet for 4 s; a fourth looks while the program is on the alternate screen, and a third attaches at the end. The first two are live at the host's final sequence and applied exactly one update per sequence since before the fixture, so they passed through the alternate screen the fourth one saw; the log prints those sequences. All three report the host's final sequence and match a grid written by hand in the test: text, cell widths, 90×28, cursor, primary screen. An observer's resize leaves the program's terminal at 90×28. | `two_clients_show_the_same_expected_grid_…` | The fixture, this test binary run inside the terminal, paces its steps with pauses so that each reaches the clients as its own update; the writer renews its 5 s control lease before each step, so a single step slower than 5 s loses it and fails the test. The TTY presenter shares the core but its painting is not checked. Input modes at a controlled reader are not checked. |
| Verified: incomplete or late state. A gap, a dropped update before the end, a malformed or escape-carrying row, an error from the owner and any frame from a retired attachment leave the last good grid unchanged and labelled last seen. An error at sequence 0 after the first screen is the relay's own (a refused or partly written command, or its failure) and leaves the view live; after a relay failure the view ends when the relay closes the connection, as it does. An end is accepted only as the next sequence or at the bootstrap cut, and a reattach starts only from a whole screen. | unit tests in [view.rs](../../Experiments/PersistentTerminal/src/view.rs) and `final_frames` | Fed by the test, not by a misbehaving host. |
| Verified: a watch always ends. No profile, no first screen, a closed connection or a refusal ends it by `--timeout` as unavailable, with the host's reason when it gave one; any reason from the host is printed without control characters (DEL and C1 included) and at most 256 characters long. `--quiet` is reached only after a whole quiet period. A target the relay's updates pass before its acknowledgement is still reached, with the screen at the target; an end that comes while watching keeps its own sequence, the one a later attachment reports. | unit tests `watching::…` in [client.rs](../../Experiments/PersistentTerminal/src/client.rs) | Fed over a socket pair, not through a host or SSH. |
| Measured: attaching to a stream that already ended shows its final screen as ended, with no target or with `--until` at its final sequence; a later sequence is not reached. An earlier one is not reached either and the status still says ended, checked by a `watching` unit test only. The relay sends profile, screen, end, then its acknowledgement, so no timer decides; if the view is lost before its end, the relay reports an error instead of acknowledging. | `attaching_to_an_ended_stream_…` | The relay learns of the end from the owner's status call. If that call fails, the relay reports an error instead of acknowledging (unit test of `pty_ended`); a failing call against a real owner was not run. The lost-view path is not tested. |
| Verified: Stop ends a shell whose last foreground job exited but is not yet reaped. macOS refuses a signal to such a group with "Operation not permitted"; Stop now counts a refused group as gone when no process in it is still running; on macOS only, as Linux signals such a group without error. | `io::stopping::…` with a stand-in shell | Found because the zero-clients proof failed twice in nine lifecycle runs before the fix, after an `env \| grep` pipeline; the log keeps the error text of the second. 16 runs in a row passed after it (see the log). On Linux the suite runs with that gate compiled out. A group with a running member that Stop may not signal still fails a foreground Stop. |

**Linux, qualified 2026-12-11.** With a newly qualified build of the pinned engine (see the build notes below), the live suite passes on Ubuntu 24.04.5 aarch64, kernel 6.8.0-155, in three consecutive runs ([log](results/linux-two-clients.log)): 37 unit tests, the one evidence-binary test and 15 lifecycle tests, the two-client proofs included. Not run on Linux, as on macOS: the timing workload and the signed-out agent test. The two helper programs are ignored as tests but did run, started by the Stop test and the two-client proof. Stop's rule for unreaped groups is compiled out there, so its test passes on Linux without exercising it. The TTY presenter's painting is not checked on either system.

## Latency and resource measurements

Explicit Stop has an additional regression on [macOS](results/mac-stop-final.log) and [Linux](results/linux-stop-final.log): the job ignores SIGHUP. Stop first obtains a kernel-confirmed pause of the direct shell, sends SIGKILL to the observed foreground and shell groups, and reaps the shell. The caller immediately removes the resource and checks that the shell never ran its queued successor command. The test then checks that the observed job disappears or becomes a zombie, not that every descendant has already been reaped at acknowledgement. The same test holds the catalogue creation lock while inspecting an existing running job.

**Key injection to first observed changed pixel in the actual Kajo drawable/compositor**, milliseconds, nearest-rank **p50 / p95 / p99**, 100 samples per complete cell. Red and green sentinels must alternate exactly. Builds were release-optimized. Each of two trials used four discarded warmups and 50 recorded keys, reversing path/load order. The synthetic PTY app repaints 18 rows per key; the heavy case also writes a repeated compiler-like line burst every 3 ms. Input pauses are jittered and sampling waits 250 µs between pixel reads. This measures scheduling, PTY, processing and presentation to a virtual display; not scanout on physical hardware. X11 sampled the Kajo window; Wayland sampled the software compositor's X11 output window, with the Kajo GTK client running in Wayland mode.

| Path | X11 quiet | X11 heavy | Nested Wayland quiet | Nested Wayland heavy |
|---|---:|---:|---:|---:|
| Direct Kajo | 18.9 / 25.4 / 26.5 | 22.5 / 47.2 / 63.6 | 23.0 / 34.3 / 35.8 | 36.6 / 50.3 / 50.5 |
| tmux baseline inside Kajo | 18.3 / 23.9 / 25.2 | 22.4 / 42.8 / 75.6 | 23.8 / 34.8 / 36.1 | 35.3 / 40.6 / 43.0 |
| Native v0 structured rows | 19.9 / 27.3 / 31.3 | 22.2 / 38.6 / 40.3 | 32.2 / 37.2 / 38.6 | 37.3 / 50.2 / 53.6 |
| Research snapshot + VT (A) | 18.2 / 23.8 / 24.9 | 18.7 / 23.6 / 24.3 | 22.7 / 34.5 / 36.4 | **Failed**, 23/100; both trials stalled, no quantiles |

[Raw X11](results/x11-final.raw) · [raw Wayland](results/wayland-final.raw) · [A X11](results/snapshot-x11-final.raw) · [A Wayland including timeouts](results/snapshot-wayland-final.raw). The native path's [first Wayland pass failed](results/wayland-first.raw) on an incorrect intermediate pixel; the final trial used synchronized paint, cell diffs, owner coalescing and readiness wakeups. The A comparison uses the pinned research owner, restores a real Ghostty snapshot, consumes ordered VT and projects its *own* dirty rows to the same widget. Its validation-only ASCII/RGB painter, input lease path, coalescing and launch order differ; the experiment compares working paths, not intrinsic wire-format speed. A ran after the main trials, not in a randomized interleaving. Do not dismiss A on an unresolved failure or promote B on speed alone. Report partial data rather than replacing failures with fast observations.

Startup entries in the raw files are time to synthetic PTY readiness, two per path/load, not percentiles or cold user-shell prompt latency. In particular, the A fixture starts its owner before launching the view. Earlier e6e0202 local decoded-attachment p50/p95/p99 was 114/151/179 µs for A vs 82/118/135 µs for B; this was a different field set and **not** presented-frame latency.

| Local fixture, native B | macOS arm64 | Linux arm64 |
|---|---:|---:|
| Fresh helper subscription → receipt of full frame, µs p50/p95/p99 (101) | 1,665 / 2,146 / 5,286 | 696 / 820 / 864 |
| History CLI invocation → JSON, µs p50/p95/p99 (101) | 3,389 / 4,109 / 6,518 | 884 / 1,099 / 1,130 |
| Initial frame bytes; 16-row history response bytes | 14,043; 511 | 14,037; 438 |
| Owner RSS, idle → after workload (KiB) | 3,216 → 3,952 | 4,124 → 4,700 |
| One 500-line build burst, observer bytes including END; frames | 73,527; 6 | 14,762; 2 |

[Mac samples](results/mac-metrics.raw) · [Linux samples](results/linux-metrics.raw). No observable change in cumulative owner CPU at the resolution of ps over approximately 3 seconds; **not zero CPU, idle wakeups or a battery measurement**. RSS excludes UI, shell, workload and transient relays; not memory unique to the process. Bandwidth is protocol bytes, not encrypted network traffic, and depends heavily on how writes coalesce. No general network capacity or 12-client scaling claim.

## Reproduce

### Engine

Use [Ghostty revision 2f1c682bc2443198540ddf5eca5e863b65489fb5](https://github.com/ghostty-org/ghostty/tree/2f1c682bc2443198540ddf5eca5e863b65489fb5), **not current tip**. The live contract forbids reuse: a cached pass cannot substitute for testing the provisioned engine. The FFI uses that C ABI, not GhosttyKit. Research source/build instructions: [native lab build notes](../../research/native-execution/lab/remote/README.md). macOS upstream asset ID 858711838, zip SHA-256 `8d2c07e67b16354f1af6a7c83501aa3c51d66dfe9564760b25e72119d67fe130`; use the universal macOS slice. The "tip" release has since moved on and that asset ID now returns 404. Ghostty's release workflow also keeps every tip build per commit; on 11 December 2026 both pinned files were fetched from `https://tip.files.ghostty.org/2f1c682bc2443198540ddf5eca5e863b65489fb5/ghostty-vt.xcframework.zip` and `…/libghostty-vt-source.tar.gz` and matched these digests, and the macOS slice matched the digest in `build.rs`. Verify the digest whatever the source; the address is not the identity. Linux source archive SHA-256 `0bd41903000c1bb53e34fcb776880b65a4be1df8f70c5f4c6ebce4a33b3c42ef`; Zig aarch64 Linux 0.17.0 archive `9e8d11661d4ae3bd57702a3832781e23ad151dde5798e16a5ccd503f65234ff8`. Build the extracted source with `zig build -j3 -Demit-lib-vt=true -Doptimize=ReleaseFast --prefix "$scratch/prefix"`. Check [actual linked artifact digests](../../Experiments/PersistentTerminal/build.rs); a different build, even from the same revision, is unqualified. Builds of this source are not bit-reproducible. On 11 December 2026 the build with `libghostty-vt.so` SHA-256 `549e7781f81375a07ba811a78b472a82bd7f339464aead165da13077017e286e` was qualified, and a second fresh build gave `21b82a58a60282bc21925a021df48e8401afb8705a2abbd921327a5f98b38d78`. So the qualified artifact itself must be kept: it is installed in a private directory on the qualifying guest and backed up outside the repository. If both copies are lost, Linux cannot be tested again until a new build is qualified. Missing/wrong engine is not a reason to bypass that check. Linux loads the shared object at run time: keep that directory trusted and stable. Additional CPU architectures need separately qualified artifacts.

```sh
# In each target checkout, with the verified artifact installed outside the repository:
mkdir -p .build
ln -s "$KAJO_VT_LIB_DIR" .build/persistent-vt   # clean checkout; also visible to Sykli's isolated environment
make persistent
make persistent-test
mkdir -p .sykli
sykli run sykli.json --json > .sykli/receipt.json && sykli verify .sykli/receipt.json --contract sykli.json
sykli run sykli-persistent.json --json > .sykli/persistent-receipt.json && sykli verify .sykli/persistent-receipt.json --contract sykli-persistent.json
CARGO_TARGET_DIR="$PWD/.build/cargo" cargo test --release --locked --manifest-path Experiments/PersistentTerminal/Cargo.toml resource_metrics -- --ignored --nocapture
```

`KPT_PROVE_PROJECT=1` is set by the live gate, which builds the real CLI beside the helper. For the separate signed-out smoke set `KPT_SIGNED_OUT_CODEX` to the absolute standalone agent executable; the fixture isolates HOME and PATH. Do not use credentials. To repeat the desktop crash test:

```sh
lab=Experiments/PersistentTerminal/validation
out=$(mktemp -d)
rustc --edition 2024 -O "$lab/desktop.rs" -o "$out/desktop"
# APP = built Kajo.app/Contents/MacOS/kajo or kajo-desktop. Linux: run in private xvfb-run.
"$out/desktop" "$APP" "$PWD/.build/kajo" "$out/new-profile"
```

For SSH, compile `remote-fixture.rs` **on the guest**, using only an empty private scratch directory containing guest kajo-host, kajo and the fixture executable; use a separate existing scratch worktree for JOBDIR. Build `remote.rs` on the client with the same rustc flags; invoke `remote LOCAL_KAJO SSH_CONFIG ALIAS ABS_REMOTE_FIXTURE JOBDIR`. The fixture never enrolls a key or loosens host-key checking. Reproduce client-power loss separately on an independently powered host, not via this VM.

```sh
# On Linux, with GTK/VTE, X11 development libraries, libXtst, Xvfb, xdotool and tmux:
rustc --edition 2024 -O "$lab/xframe.rs" -o "$out/xframe"
export FRAME_PRIVATE_XVFB=1 KPT_BINARY="$PWD/.build/kajo-host"
dbus-run-session -- xvfb-run -a "$out/xframe" "$PWD/.build/kajo-desktop" "$out/x11" > "$out/x11.raw"
KPT_INPUT_ONLY=1 dbus-run-session -- xvfb-run -a "$out/xframe" "$PWD/.build/kajo-desktop" "$out/input"
# Repeat with KPT_TEST_CAGE=/absolute/path/to/cage for nested Wayland. Use a private
# XDG_RUNTIME_DIR (0700); fixture selects wlroots X11/pixman and GDK_BACKEND=wayland.
rustc --edition 2024 "$lab/quantiles.rs" -o "$out/quantiles"
"$out/quantiles" x11 "$out/x11.raw"
```

For A, build `native-host` from the [included host sources and instructions](../../research/native-execution/lab/host/README.md). The viewer’s two reference modules are byte-for-byte copies of the included research engine and host protocol and are explicit gate inputs. Build `rustc --edition 2024 -O "$lab/snapshot-frame.rs" -L "$KAJO_VT_LIB_DIR" -C "link-arg=-Wl,-rpath,$KAJO_VT_LIB_DIR" -o "$out/a-view"`. Repeat the xframe invocation with `KPT_SNAPSHOT_ONLY=1 KPT_RESEARCH_HOST=/absolute/native-host KPT_RESEARCH_VIEW="$out/a-view"` and a new output directory. This binary is **not** a production attachment option. Earlier exploratory comparator trials are retained separately, not pooled. Select the expected run profile (x11, wayland, snapshot-x11, snapshot-wayland or resources); even a wholly missing series must be reported. The quantile tool exits **4** on an incomplete series.

## Before a product release

1. **Prove interaction fidelity.** Hardware macOS/Wayland keystroke-to-frame, fonts and fallback, bidi/emoji/ligatures, IME candidate positioning, HiDPI, selection/clipboard under mouse capture, screen reader navigation, richer key protocols, and accessibility of history. Graphics intentionally disabled: design a bounded inline image capability without enabling host/client file access. Native widgets do not make these claims true automatically.
2. **Prove failure and performance limits.** Independent machine shutdown/sleep and reattach from another authorized device deferred; OS logout policies, physical GPU/power, sustained high-latency SSH, disk-full creation, full concurrent-client and multi-session stress, long-idle retention and slow observer memory need further qualification. Raw shell environment is deliberately not copied wholesale. No files or artifacts move with a handle.
3. **Harden the owner/package.** Replace hand-maintained FFI with a qualified binding pipeline or an explicitly reviewed ABI change process. Qualify deterministic release builds and library loading/security on both OSes. Add operational policy for abandoned owners, bounded catalogue cleanup and disk budgets; never silently stop live terminals to make space.
4. **Improve discovery and the view.** Native menu to create/find/reattach and show unknown vs stopped; retain direct local shell as default. Evaluate a dedicated native grid surface if this widget adapter cannot meet measured accessibility or latency targets. Persist only user-selected workspace references, not control tokens or automatic restart instructions.
