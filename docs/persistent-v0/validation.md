# Evidence and release gates

**Measured** means the linked fixture ran. **Verified** refers to source or a test assertion. **Inferred** is a consequence of the ownership model, not a device test. **Unknown** is not a pass. The base app is Kajo 0.2.0, commit 5d926a7; the native research baseline is e6e0202. Tested 2026-12-10, Apple M4 Pro, macOS 27.2.1 arm64, rustc 1.97.1. Linux: Ubuntu 24.04.5 aarch64, kernel 6.8.0-151-generic, four Lima vCPUs, VTE GTK4 0.76.0, tmux 3.4. These are not independent power domains.

| Assertion | Evidence | What it does not establish |
|---|---|---|
| Measured: close/kill and reopen a real Kajo app; same shell with no attached client in between | [rebuilt macOS app](results/mac-app-final.log), [installed macOS app](results/mac-desktop.log), [Linux desktop](results/linux-app.log) | App-process tests, not physical keyboard-to-photon or cross-device tests. |
| Measured: kill the SSH transport, wait at zero attachments, reconnect to the same Linux shell; its private variable and background progress survived | [final SSH run](results/ssh-final.log), [driver](../../Experiments/PersistentTerminal/validation/remote.rs) | Not laptop power loss, VM restart, or a second independently authorized machine. |
| Measured: two attachments, controller conflict/release/acquire, observer cannot write/resize, real PTY sizes, original modified Vim buffer and private application variable, explicit stop/reap/remove; lost owner stays unknown, stale request rejected | [Mac](results/mac-review-fixes.log), [Linux](results/linux-review-fixes.log) (12 unit and 12 lifecycle tests each, on the code as it is now), [assertions](../../Experiments/PersistentTerminal/tests/lifecycle.rs) | No checkpoint, arbitrary process recovery, authenticated multi-tenant isolation, or guarantee about disowned descendants. |
| Measured: signed-out Codex kept its PID and start time | [macOS smoke](results/mac-test.log) | No real account, prompt, old transcript, API call or real agent task. The log is from an earlier revision. The test is now ignored unless `KPT_SIGNED_OUT_CODEX` is set and it is run with `--ignored`, and it fails if the binary is missing; the current logs show it as ignored, not passed. |
| Measured: composed é and application-mode Up arrive as c3 a9 1b 4f 41 inside the real hosted job | [GTK input fixture](results/ime.raw); [driver](../../Experiments/PersistentTerminal/validation/xframe.rs) | GTK simple composition, not Japanese/Chinese candidate windows, VoiceOver, AT-SPI or a physical keyboard. |
| Verified: wide graphemes have explicit continuations; history excludes those continuations; control text and duplicate/partial screen rows are rejected; real project/Return bridge works | [host unit tests](../../Experiments/PersistentTerminal/src/lib.rs), [live contract](../../sykli-persistent.json) | Not proof of glyph fallback/emoji/ligature fidelity for all fonts. |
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

The first proof cases of [When is it the same terminal?](../execution-backbone.md#first-proof-before-a-new-interface) on macOS arm64 with the pinned engine. Two of them ran against a real owner through headless `watch` clients; the third, incomplete or late state, is checked by unit tests only. The TTY presenter uses the same core; what it draws is checked separately, in [The attached view](#the-attached-view). Log of three consecutive runs, and of the runs that found the Stop failure: [mac-two-clients.log](results/mac-two-clients.log).

Each of these checks was broken on purpose, one at a time, and its test failed: the gap check; refusing frames from a retired attachment; a first frame that is not a screen; the end rule; retiring an attachment lost before its first screen; a reattach laid over the old grid; answering live before the relay acknowledges the attachment; the relay passing on a known end first when it did so before reading the view in a thread (five runs of five failed without it); the width expectation; the fixture's last line. The tests for the error rule, the quiet period, an end's own sequence, keeping the screen at a target reached before the acknowledgement, filtering the host's text and the Stop fix failed before their code changed. The output of these deliberate breaks was not logged; only the runs in the log were. One check was taken out without a test failing: the relay now reads the view while it asks the owner's status, and the end arrives during that call, so the order test passes even without the relay's wait for it. The wait makes the order a guarantee; no test forces the slow path.

| Case | Test | What it does not establish |
|---|---|---|
| Measured: same execution with zero clients. A writer sets a random unexported variable; it and a headless client close; after zero attachments both reattach; the same shell PID answers with the same value, and the variable was never exported. After stop and remove, a replacement with the same name gets a new handle. The old handle names the removed resource, so the catalogue refuses it before any owner is reached: it cannot attach, and watching it reports unavailable with the reason. The replacement shows no attachment, controller or output change from those attempts. | `the_same_execution_survives_zero_clients_…` | No restart, sleep or second machine. The owner's own incarnation fence is not exercised here; `the_owner_itself_refuses_…` covers it. |
| Measured: same view at the same host sequence. Two headless clients attach before the fixture and stop once the stream has been quiet for 4 s; a fourth looks while the program is on the alternate screen, and a third attaches at the end. The first two are live at the host's final sequence and applied exactly one update per sequence since before the fixture, so they passed through the alternate screen the fourth one saw; the log prints those sequences. All three report the host's final sequence and match a grid written by hand in the test: text, cell widths, 90×28, cursor, primary screen. An observer's resize leaves the program's terminal at 90×28. | `two_clients_show_the_same_expected_grid_…` | The fixture, this test binary run inside the terminal, paces its steps with pauses so that each reaches the clients as its own update; the writer renews its 5 s control lease before each step, so a single step slower than 5 s loses it and fails the test. The TTY presenter shares the core; its drawing is checked in [The attached view](#the-attached-view). Input modes at a controlled reader are not checked. |
| Verified: incomplete or late state. A gap, a dropped update before the end, a malformed or escape-carrying row, an error from the owner and any frame from a retired attachment leave the last good grid unchanged and labelled last seen. An error at sequence 0 after the first screen is the relay's own (a refused or partly written command, or its failure) and leaves the view live; after a relay failure the view ends when the relay closes the connection, as it does. An end is accepted only as the next sequence or at the bootstrap cut, and a reattach starts only from a whole screen. | unit tests in [view.rs](../../Experiments/PersistentTerminal/client-core/src/view.rs) and `final_frames` | Fed by the test, not by a misbehaving host. |
| Verified: a watch always ends. No profile, no first screen, a closed connection or a refusal ends it by `--timeout` as unavailable, with the host's reason when it gave one; any reason from the host is printed without control characters (DEL and C1 included) and at most 256 characters long. `--quiet` is reached only after a whole quiet period. A target the relay's updates pass before its acknowledgement is still reached, with the screen at the target; an end that comes while watching keeps its own sequence, the one a later attachment reports. | unit tests `watching::…` in [client.rs](../../Experiments/PersistentTerminal/src/client.rs) | Fed over a socket pair, not through a host or SSH. |
| Measured: attaching to a stream that already ended shows its final screen as ended, with no target or with `--until` at its final sequence; a later sequence is not reached. An earlier one is not reached either and the status still says ended, checked by a `watching` unit test only. The relay sends profile, screen, end, then its acknowledgement, so no timer decides; if the view is lost before its end, the relay reports an error instead of acknowledging. | `attaching_to_an_ended_stream_…` | The relay learns of the end from the owner's status call. If that call fails, the relay reports an error instead of acknowledging (unit test of `pty_ended`); a failing call against a real owner was not run. The lost-view path is not tested. |
| Verified: Stop ends a shell whose last foreground job exited but is not yet reaped. macOS refuses a signal to such a group with "Operation not permitted"; Stop now counts a refused group as gone when no process in it is still running; on macOS only, as Linux signals such a group without error. | `io::stopping::…` with a stand-in shell | Found because the zero-clients proof failed twice in nine lifecycle runs before the fix, after an `env \| grep` pipeline; the log keeps the error text of the second. 16 runs in a row passed after it (see the log). On Linux the suite runs with that gate compiled out. A group with a running member that Stop may not signal still fails a foreground Stop. |

**Linux, qualified 2026-12-11.** With a newly qualified build of the pinned engine (see the build notes below), the live suite passes on Ubuntu 24.04.5 aarch64, kernel 6.8.0-155, in three consecutive runs ([log](results/linux-two-clients.log)): 37 unit tests, the one evidence-binary test and 15 lifecycle tests, the two-client proofs included. Not run on Linux, as on macOS: the timing workload and the signed-out agent test. The two helper programs are ignored as tests but did run, started by the Stop test and the two-client proof. Stop's rule for unreaped groups is compiled out there, so its test passes on Linux without exercising it. The TTY presenter's painting was not checked on either system then; it is since, in [The attached view](#the-attached-view).

**Linux x86_64, qualified 2026-12-15.** With a build of the pinned engine for x86_64 (see the build notes below), `make persistent-test` passes on Fedora Linux 45, kernel 7.3.6, in five consecutive runs at d484a04 and three more at acf7d8d, the last change to the host ([log](results/linux-x86_64.log)): 129 tests each. Two host bugs were found and fixed on the way, neither in the engine:

- **An ignored interrupt was handed on.** The suite ran as a background job, which has SIGINT ignored, and the owner passed that to every program in its terminals, so the interrupt character stopped nothing. `control_calls_are_answered_while_output_floods` failed every run. The owner now resets those signals before it starts a terminal's shell; `an_interrupt_reaches_a_program_though_the_host_was_started_ignoring_interrupts` checks it.
- **The owner exited before viewers were told of a stop.** A viewer's end is written by its connection's thread, which could lose the race with the owner's exit; the viewer then reported a lost host. It showed as one failure of `stop_ends_background_jobs_of_the_session_and_tells_viewers_it_ended` in three runs. The owner now waits for those writes; `every_viewer_is_told_of_a_stop_before_the_owner_goes` failed 22 of 48 runs under load before and none after.

An earlier single failure of `the_attached_view_draws_the_cells_and_cursor_the_host_holds`, in a run of a since reverted change (489e93b), showed the view reconnecting after a stop: consistent with the second bug, not shown to be it.

## The attached view

`the_attached_view_draws_the_cells_and_cursor_the_host_holds` runs `kajo-host attach HANDLE --observe` inside a second persistent terminal, one row taller than the watched one, because the view keeps its last row for its status line. That terminal's own engine reads what the view draws. The test compares what that terminal then holds with what the host holds, cell by cell: width, style, text, foreground and background, and the cursor's position and visibility. A fixture program in the watched terminal goes through five steps, and the test compares after each one:

1. Every style the view draws (bold, italic, faint, blink, inverse, invisible, strikethrough, overline, underline), true and palette colours, blank cells with a background, wide and combining text, and a visible cursor away from the text. The view attaches after this step, so it is drawn as a fresh screen.
2. Changes the view draws cell by cell: a hidden cursor, a wide character overwritten by two narrow ones, a shorter line, new colour on old text, a wide character where nothing was, a background taken away, and the rest of a line erased with a background colour.
3. The alternate screen.
4. Back to the first screen, with the cursor shown again.
5. The cursor hidden again.

It also waits for the status line to name the role. It then checks that detaching leaves the alternate screen, shows the cursor the view hid for step 5, and hands the terminal back to a shell that runs a command. A failed comparison names the differing cells, up to three per row. A refusal for a moment from a busy owner is retried until the 8 s limit.

These parts were broken on purpose, one at a time, on macOS, and the test failed at the step that exercises each one:
- each of the nine style codes;
- palette colours;
- foreground and background swapped;
- blank cells drawn after a change;
- a background on blank cells (caught at step 2, by the erased line);
- the second half of a wide character;
- showing the cursor;
- the role in the status line;
- leaving the alternate screen on detach;
- showing the cursor on detach.

The first version of the detach check passed without the view showing the cursor, because the cursor was already visible; the read-only review found that, and step 5 is the fix. Not broken on purpose: combining text, and the switch to the alternate screen. The output of those breaks was not logged.

Three runs in a row passed on macOS arm64 and on Ubuntu 24.04 aarch64, at under a second each ([log](results/attached-view.log)). On Linux, breaking how the view draws blank cells after a change also failed it.

Not checked:
- a view smaller than the host's terminal, where the view cuts rows and columns off;
- resizing the view's own terminal while it watches;
- a wide character in the last column, which the view leaves out;
- underline styles other than a single line, which the view draws as one;
- the history pages;
- the view after the stream ends or the host ends it with an error;
- the view while it holds control: mouse reporting, resize, typing. An observer never turns mouse reporting on, so turning it off on detach is not tested either;
- other terminals: the judge is the engine the host itself uses, not Terminal.app, VTE or another emulator.

The comparison reads a blank cell as a space, because the view draws an empty cell as a space and the two look the same.

## The attached view reconnects

When its connection is lost, `kajo terminal attach` does not exit:
- It keeps the last screen and says on its status line that it is reconnecting.
- If it held control, it warns that its last keys may not have arrived. The warning stays, through failed attempts and after reattaching, until the view holds control again.
- It tries again after 1 s, backing off to 10 s. An attempt that shows no screen within 15 s counts as lost.
- It reattaches as an observer, whatever it first asked for.
- It follows again only after a whole new screen.
- It drops what is typed in the meantime. A Ctrl-] typed then does not wait for its command key across the reattachment.
- It shows a refusal from the host while it keeps trying: a busy owner refuses for a moment, and the fenced handle never reaches another terminal.

An end from the host, or a detach, stops it. Detaching while cut off says the outcome is unknown and exits non-zero, as losing the connection did before. An error from the owner that carries a sequence still ends the view with its reason, as before.

On detach, the live relay is finished only after the view has given the terminal back and stopped reading its frames. The view then waits for it at most 3 s, and stops it after that, saying so, as `send` already stopped a relay that did not end.

Five live tests run the view inside a second terminal, as above:

- **`after_its_relay_dies_the_view_reattaches_observing_and_drops_what_was_typed`** (local). The view attaches with `--control` and types through to the terminal; then its relay is killed. The test sees:
  - the lost notice with the warning about keys;
  - the view back as an observer, still warning about the keys, showing the host's cells;
  - nothing typed while lost or while observing reaching the terminal. The view drops it itself: the host never answers "read-only", which it would if the view sent anything.

  Ctrl-] a, repeated until the dead relay's lease lapses, then takes control again, and typing works.
- **`over_ssh_the_view_reattaches_after_a_cut_and_follows_the_terminal`.** The view runs over the system `ssh` through the test proxy. The connection is cut; the view reattaches and shows a new line written in the terminal afterwards.
- **`over_ssh_the_view_reattaches_after_the_network_goes_silent`.** The proxy holds every byte both ways and closes nothing. Only SSH's keepalive (`ServerAliveInterval=10`, `ServerAliveCountMax=3`) can notice, and it did after 39.3 to 40.0 s in every logged run. The view then reattaches.
- **`over_ssh_a_view_whose_terminal_was_removed_says_why_and_keeps_trying`.** The terminal is stopped and removed while the view is cut off. The reattachment is refused and the view says so. Two more attempts follow, which happens only if the one before was handled. A detach then says the outcome is unknown.
- **`over_ssh_detaching_from_a_busy_terminal_ends_while_the_way_out_is_held`.** The terminal streams output, the proxy holds the way to the host, and the view detaches. The way out stays held until the shell has answered. The viewer's terminal must be back within 1.5 s. The relay cannot end while its end never reaches the host, so the view must stop it, say "the connection did not end within 3 s", and hand the shell back within 6 s, all while held. Only a relay stopped at the limit gets that message; one that ends by itself with an error says "connection ended without confirmation". The test does not measure the 3 s themselves.

  The first version of this change waited for the relay while the relay's frames went unread, and hung there with the viewer's terminal raw. The review found it hanging for over 15 s; with that order put back, this test fails.

  This test first failed on Linux, but because of the test: there the prompt shares its row with the shell's answer ("$ free-9"). Its match now allows that.

These were broken on purpose, one at a time, on macOS, and each break failed a test:
- **Exiting when the connection is lost** (the behaviour before this change).
- **Reattaching with the first policy.** The view came back as controller, taking the keyboard without being asked.
- **Leaving out the warning about keys.**
- **Exiting at a refusal.**
- **Turning off SSH's keepalive.** The silent test then saw no loss within 60 s.
- **Waiting for the relay before letting go of its frames.**
- **Removing the 3 s limit on the relay at detach.**

Unit tests cover the write-failure path: an end from the host, a lost connection without one, and frames from a superseded connection. For three runs in a row of the five tests on macOS arm64 (OpenSSH 10.5) and Ubuntu 24.04 aarch64 (OpenSSH 9.6), see the [log](results/view-reconnects.log).

Limits and what was not run:
- **A silent drop over SSH takes about 40 s to notice.** Until then the view shows the old screen as if live.
- **The reason shown for a removed terminal is raw.** It is the host's own "No such file or directory".
- **Taking control again right after a cut can be refused as busy** while the lost connection's lease lasts, up to 5 s. The test retries; it does not assert the refusal.
- **Keys typed while cut off are dropped without a count.**
- **Over SSH, the view was tested only attached with `--observe`.** Coming back as an observer after holding control, and the warning about keys, were tested locally only.
- **Only local cuts were run.** The cuts were a local proxy and a killed process. No real network change (Wi-Fi to cellular), sleep or second machine.
- **A reattachment while the history pages are open is not tested.**

## Sending from the attached view

Ctrl-] s opens a draft on the view's status line:
- **Typing stays in the draft.** Keys edit it in the view and never reach the terminal as typed. Esc alone or Ctrl-C cancels; Ctrl-U clears. An escape sequence typed as part of a line, such as Delete, a function key or Alt with a key, is skipped.
- **A paste stays in the draft whole.** Its line breaks stay (a CR LF is one, even split across reads), and its other control characters, DEL included, are dropped. Nothing in a paste cancels, deletes or sends.
- **Enter submits it once** through the receipt-bearing `SUBMIT`, followed by a carriage return. An empty draft is nothing to send: before the review it went out as a bare carriage return. It does so only while the view holds control. Without control, or offline, Enter says why and keeps the draft.
- **The status line says what the receipt says:** written with its byte count, partly written, refused, busy or duplicate.
- **A new draft shows the last outcome as its note,** and any new outcome (a receipt, a loss, an end) replaces the draft's older note, so no outcome goes unseen. Cancelling a draft brings the key hints back once that outcome is final. The role is drawn again only while live; after a loss or an end, the status line keeps saying so.
- **An attachment asked for with `--observe` is offered only the keys it can use:** detach and history. Ctrl-] s there opens no draft; it says the view only observes.
- **"May have been sent; not resent"** when the connection is lost, or the stream ends, before the receipt. That includes a stream that ends after a failed write, where a receipt read while draining is not applied.
- **Nothing is resent,** after a reconnect either.
- **The view asks each new connection's host whether it confirms sends.** A relay older than receipts refuses that question as an unknown operation; then Send is off, Enter says so, and the refusal is not shown as news. A host that has not answered within 5 s is said not to have. An Enter pressed before the answer is held and the draft sent once the host says yes, within the 5 s. Any key into the draft (a paste marker included), a cancel, a loss, an end, a refusal, or no answer in time withdraws it; then nothing is sent. Its note, "sends when answered", shows only while it is held, so it cannot outlive it; a withdrawal by a late answer, a loss, an end or a reattachment says "not sent; Enter again".
- **Notes beside a draft are short labels,** such as "last: may have been sent" or "take control first: Ctrl-] a". The status line, outside a draft, gives the outcome in full. A note is cut before the draft gets fewer than 8 columns, so what is typed always shows, keeping its end. The status line is measured in screen columns, wide text counting two.

Three live tests, the view running inside a second terminal, 80 columns wide:
- **`in_the_view_a_line_is_sent_once_with_its_receipt_and_only_with_control`** (local).
  - While the draft is open, nothing reaches the terminal.
  - Enter writes the line once: the host counts its 19 bytes, the command appears once and its output once, and the status line reads "Sent: written, 19 bytes".
  - The next draft shows the first one's outcome as its note.
  - A bracketed paste with an Esc, a Ctrl-C and a CR LF in it stays in the draft whole, with one line break. Esc then cancels, and nothing reaches the terminal.
  - After releasing control, Enter says "take control first" and keeps the draft. Esc cancels it, and the host's count does not move.
  - A draft open when the terminal ends goes offline. Cancelling it leaves "Terminal stream ended" on the status line, not the old role.
- **`over_ssh_a_send_cut_before_its_receipt_may_have_been_sent_and_is_not_resent`.**
  - The view holds control over SSH through the test proxy.
  - The proxy holds the way back, so the line reaches the host and the host writes it, but the receipt never arrives; then the connection is cut.
  - The view says the send may have been sent, and keeps saying so after it reattaches as an observer.
  - The view then takes control again: an observer could not have resent anything, so this is what shows nothing was kept to resend. The host's count stays at one line, and its output appears once.
- **`over_ssh_a_draft_open_across_a_cut_shows_that_the_last_send_may_have_been_sent`.**
  - While the first send's receipt is held, a second draft's Enter is refused ("last send awaits its receipt").
  - The connection is cut. That draft's note turns to "last: may have been sent".
  - After control is taken again, the host has written only the first line, once.

The view drawing test also checks that Ctrl-] s in an `--observe` view opens no draft, and that once the terminal has ended it leaves "Terminal stream ended" on the status line instead of a role. Every place the view sets its status line names a role only while live.

Three runs in a row of the three live tests passed on macOS arm64 and Ubuntu 24.04 aarch64 ([log](results/view-sends.log)).

Unit tests cover:
- editing the draft, including pastes and escape sequences;
- the draft line: its note whole, its end kept, wide text, no control characters;
- cutting the status line by columns;
- the wording of every outcome.

These were broken on purpose, one at a time, on macOS, and each break failed a test:
- **Draft keys going to the terminal.**
- **Enter sending without control.** The host's own "read-only" refusal then showed, so the host refuses it too.
- **Leaving out the carriage return.**
- **Not marking an outstanding send as lost on a cut.** After reattaching, the view said "Sending" again.
- **An Esc inside a paste cancelling the draft.** Before the review, the rest of such a paste reached the terminal as typed.
- **Drawing the role again on every cancel.** After the end, the status line then claimed a role.
- **Leaving the last outcome out of the draft's note.**
- **A pasted CR LF split across reads counted twice.** Caught by the unit test.
- **Keeping an older note across a loss.**
- **Notes beside the draft at full length.** The draft had no room.
- **An `--observe` view opening drafts.**
- **An `--observe` view's Ctrl-] s drawing the role after the end.**
- **An empty draft sent as a bare carriage return.** The SSH tests first press Enter on an empty draft to see that the host's receipts answer is in; with the carriage return they never see "nothing to send".

Not checked:
- **A partly written, busy or duplicate receipt in the view.** Only their wording is unit-tested; the owner's receipts themselves are tested in [Input receipts](#input-receipts).
- **A host without receipts, or one that never answers.** No live test.
- **The draft at widths below 50 columns.** The width rule for characters is a short list of ranges, not full Unicode widths.
- **The held Enter itself, and what withdraws it.** The answer arrives milliseconds after attaching, so no test forces Enter before it; the withdrawal rules rest on the code and its review. The new SSH test met that race once in the full Linux suite, before the Enter was held: the view asked for Enter again and sent nothing. The suite then passed twice with the fix.
- **Sending while the history pages are open.**
- **Bytes typed after Enter in the same read.** They are dropped.

## Kajo's colours on the host

The host's terminal resolves cell colours with Kajo Ink's palette: the sixteen ANSI colours of the `KAJO` preset in `rust/theme.rs`, then the standard 6×6×6 cube and grey ramp ([`lib.rs`](../../Experiments/PersistentTerminal/src/lib.rs)). Rows carry resolved colours, so every viewer that paints colours shows the same ones: the attached view in another terminal and the Mac app's painter ([Painting the screen](#painting-the-screen)), then the phone. Cells with the default colours still carry none, and each viewer uses its own ground and text.

| Case | Check | What it does not establish |
|---|---|---|
| Verified on macOS: red, bright red, yellow, cube colour 196 and grey 244 resolve to `#EE5232`, `#FF6E4A`, `#F4C300`, `#FF0000` and `#808080`; a reset cell carries no colour. After a full reset (`ESC c`), and after a program's change to red (OSC 4) is undone with OSC 104, red is Kajo's again; while changed, it is the program's. | `palette::the_host_resolves_ansi_colours_…` | A viewer's own theme: a Kajo Paper viewer gets Ink's colours, which are tuned for a dark ground. A program that changes the palette (OSC 4) changes it for every viewer. |
| Verified on macOS: the host's sixteen equal the `KAJO` preset in `rust/theme.rs`, read from the repository at run time; comments and digit separators in its list are ignored. | `palette::the_hosts_sixteen_colours_…` | Linux: not run there yet. |

Each was broken once and failed: a host that never sets the palette fails the first; one colour changed by one step fails both.

## Input receipts

Step 2 of [Salomoniko](../salomoniko.md), as decided in [input receipts](../input-receipts.md): what happened to submitted text. Measured on macOS arm64 and on Linux aarch64 with the pinned engines: three consecutive runs each at cb6d658, all passing, the handoff tests included ([macOS log](results/mac-input-receipts.log), [Linux log](results/linux-input-receipts.log)); before that, three per system at bd4afcf and six at 69534a6, all passing.

| Case | Test | What it does not establish |
|---|---|---|
| Measured: a submission that is not text is refused and writes nothing: a command followed by an escape sequence (a paste end marker), Ctrl-C, invalid UTF-8. Newline, return and tab are text: a submission containing tab and newline bytes, and one ending in return (which ran the command), were written in full. The client does not send such text either. | `the_owner_refuses_submissions_that_are_not_text`, unit tests `text_only::…`, `submit::tests::control_characters_…` | What a program does with them: a submission is typed, not pasted, so a line editor (bash, zsh) takes tab and return as the Tab and Enter keys. The rule is by character class and assumes the program reads UTF-8; with no locale set, readline can read a non-ASCII byte as Meta. |
| Measured: an expired lease (held 100 ms, used 200 ms later) and an ended terminal are refused and write nothing; a submission queued at the owner whose caller then left is refused ("the caller is gone") and never written; the owner asks the caller's socket directly at that moment, and the test passes on that check alone. | `an_expired_lease_…`, `a_submission_whose_caller_left_…` | An owner backed up for longer than the relay's 3 s patience, which the caller-gone test stands in for. |
| Measured: the owner answers each submission once. Written, with the host's `submitted=` count equal to it; the same request id again gets its original receipt flagged as a repeat, also without the lease, and the shell does not run it twice; a stale incarnation is refused even for a known id; a new id without the lease, and empty text, are refused and write nothing. The ledger never forgets an id within the session (unit test with 5,000). | `the_owner_answers_each_submission_once_…` | That a program read or acted on what was written. |
| Measured: a program that stops reading gets "partly written". Comment lines are submitted until one is not written in full; that one is partly written, and `submitted=` equals the bytes written in all. In the logged runs, macOS: 1,022 of 8,128 bytes, after 1,022 in all; Linux: 5,632 of 8,128, after 13,760 (an earlier Linux run: 7,168 after 15,296). | `a_program_that_stops_reading_…` | The terminal input queue size; it differs by system, and the test does not assume one. |
| Measured: `kajo terminal send` reports the outcome as JSON. An observer asking to submit is refused as read-only; while someone else holds control, `send` says it is unavailable; neither writes anything. | `send_says_what_happened_…` | A phone or other client than this CLI. |
| Measured: a second submission while one is held up on a full input queue is answered "busy" at once; only the first was written. Sixty submissions sent one after another, each after its receipt, are all written, never busy. | `a_second_submission_…`, `submissions_sent_one_after_another_…` | Queueing: there is none, by decision; the busy submission, sent again after the first one's receipt, is new to the owner. |
| Measured: after 70 later receipts, a repeated id gets "duplicate", flagged, and nothing is written. A submission held up on one terminal does not make another terminal busy. | `submissions_sent_one_after_another_…`, `a_submission_held_up_on_one_terminal_…` | |
| Measured: typing cannot overtake an outstanding submission. Enter sent right behind a submission held up on a full input queue is refused with an explicit error, and the submission's receipt still arrives. | `typing_cannot_overtake_…` | Resizing, which is not refused. |
| Measured: an answer lost after the write. The host wrote the text once; the client left before reading the receipt; once its lease lapsed, a new attachment resent the same id, which got the original receipt flagged as a repeat, and the text was still there once. | `an_answer_lost_after_the_write_…` | A route cut before admission against a real host: that case is the client's own (no receipt, "may have been sent", nothing resent) and is unit-tested. |
| Measured: with over a megabyte of output flooding, a receipt still comes in 0 to 2 ms (bound 2 s). | `a_receipt_still_comes_promptly_…` | Through an attached view: the test talks to the owner directly, because a view nobody reads is dropped under a flood, as designed. |
| Measured: handoff. Talking to the owner directly, two requests for control are sent together; the owner takes them in turn, so exactly one gets control and the other is told it is held. The winner submits, its control lapses, and the other client takes control. Then the old writer's submission, typing, resize, renewal and release arrive: the submission gets a refused receipt and nothing is written, the other four are refused, the size is unchanged, and the new writer keeps control and writes. Only the two writers' own text runs, and `submitted=` counts only theirs. Through two relays, a desk client that stopped renewing loses control on the owner's clock; once a second client has taken over, the desk's next submission gets a refused receipt. | `after_control_passes_…`, `a_desk_client_whose_control_lapsed_…` | Requests held in a real network queue: the test sends the old writer's requests after the handoff instead. Keys, mouse and interrupts from the old writer, which pass the same check as typing but are not sent. A phone or a second machine. Observer-only grants asking for Stop, removal or publication to Return: there are no delegated grants yet. |
| Verified: the codec refuses receipts whose counts contradict their outcome; the ledger returns a repeated id's receipt, then only the id, and never forgets the id (5,000 ids); the relay passes the owner's receipt unchanged, answers "refused" when the owner refused before taking the request or it never left, and "unknown" when the answer was lost or is not this submission's receipt; the client shows each outcome only for its outstanding submission, and a lost connection before the receipt as "may have been sent", never resending. | unit tests `receipts::…`, `ledger::…`, `relay_receipts::…`, `send_exit::…`, `submit::tests::…` | Fed by the tests, not by a misbehaving host. |

Each of these was taken out on purpose, one at a time, on macOS, and its test failed: the owner's check for repeated ids (two tests), the relay's busy answer, the partly-written outcome, the relay's "unknown" for a lost answer, the owner's lease expiry for submissions, and the client's text check. For handoff: the lease check on renewal, release and resize, the refusal to hand out control while it is held, and the owner's check that a submission comes from the current holder rather than any holder (that one fails both handoff tests). Each of those breaks also fails an older test, but no older test sends a former holder's token after another client has taken control; the handoff tests do, directly and through two relays. The owner's text check was first written to accept anything, and the real owner then wrote a paste break-out in full. The tests for remembering every id, refusing a stale incarnation first, refusing typing while a submission is outstanding, refusing a submission whose caller left, and `send`'s exit message failed before their code changed. Their output was not logged.

One race was found and fixed rather than proved by a test. The relay wrote a receipt before clearing its own outstanding mark, so a fast client could be told "busy" although it had waited; this happened once on Linux under heavy echo. The mark is now cleared through the relay's in-order queue first. `submissions_sent_one_after_another_…` did not reproduce the race before the fix (three runs on macOS, six on Linux), so the ordering, not that test, is the proof. After the fix, twelve full runs (six per system) passed.

A receipt's "written" means the terminal driver took the bytes. In line mode (a program reading lines without its own editor, such as dash or `read`), a single line longer than the driver keeps (about 4 KiB on Linux, about 1 KiB on macOS) is cut short there, and the shorter line runs; bash and zsh edit lines themselves and are not affected. Capping the length of one line is not done.

Not tested: paging history while a submission is outstanding; an old relay or owner against a real host; the relay's own handling of a refused `FEATURES` (only the client's is unit-tested). Limits by design: a busy owner at `FEATURES` turns Send off for that attachment until it reattaches; an observer is told `receipt-v1` although it cannot submit until it takes control; a repeated id with different text gets the original submission's receipt when the lengths match, and "unknown" from the relay when they do not; nothing is written either way.

## Lists

| Result | Evidence | Does not show |
|---|---|---|
| Measured, macOS and Linux: with 5 of 6 terminals frozen, a list took 0.41 s, named those five `unknown`, kept its order and the state of the sixth, and named all six running once they were let go on. Before, two frozen ones took 6.0 s | `frozen_terminals_do_not_hold_up_the_list_…` | More than 16 frozen terminals; each further 16 add another 400 ms. |
| Measured, Linux: connecting to a stopped process whose queue is full ends in time. Without the bound it hung until the run was ended after 15 s. macOS refuses such a connection by itself | `connecting_to_a_stopped_process_…` | A view attaching to such a terminal still connects without a bound. |
| Measured: over SSH, a closed port, a host that takes the connection and stays silent, an unknown host key, a changed host key, a refused key and a missing helper each get one line that names the cause. The silent one got no answer in ten minutes before, and now ends after 10 s | `a_list_over_ssh_says_why_the_host_gave_none` | A real network that goes silent; the server is on the same machine. |
| Measured, macOS and Linux: an answer is printed although the connection then ends badly or stays open, such as the handle of a terminal that was made; a host that answers with something else is let go within 5 s | `what_a_host_answers_is_kept_or_refused_…` | |
| Measured: a helper that stalls in the middle of its answer is given up on after 20 s; it hung before | `a_helper_that_stalls_in_its_answer_is_given_up_on` | The same for `send`, `watch` and an attached view, which have limits of their own or none. |

Times are from single runs, debug builds, on a busy Mac and a virtual machine on it, 29 December 2026.

## Client core

Step 3 of [Salomoniko](../salomoniko.md), as decided in [the platform boundary](../platform-boundary.md). The replica, the composer, the frame codec and the cell codec are a crate of their own, [`client-core`](../../Experiments/PersistentTerminal/client-core), which `kajo-host` uses by path; their 23 unit tests moved with them, and the host's 29 unit and 29 lifecycle tests pass unchanged on top of it.

| Case | Check | What it does not establish |
|---|---|---|
| Verified: the core's unit tests pass; it builds for iOS (a library, not an app); it has no dependencies for any target, feature or test; its compiled iOS code calls nothing in the standard library's process, network, file, thread, environment, OS or standard I/O parts; no Rust file in the crate names those, nor paths, included files, build-time environment or printing; it forbids `unsafe`. | `make client-core-check` (the repository gate's `client-core` task) and `#![forbid(unsafe_code)]` | That an iOS app links and runs it: there is no iOS SDK on the measuring Mac. The word check reads the source and skips whole-line comments, so it is a guard, not a proof; the symbol check sees only code compiled in the core itself, not generic code compiled where it is used. Between them a slip is likely caught, not certainly. |

Each part of the check was broken once on macOS and failed with its own message: a dependency added plainly, only for iOS, behind an optional feature, and only for tests; `std::process` used; `thread` named in a grouped `std` import; printing; `Path::exists`; `std::process::id` on a line that also holds `"a:1://"`; a source file that cannot be read; `include_str!`, `include_bytes!` and `option_env!`; printing and `Path::exists` again with only the symbol check running; stand-in `nm` programs that fail, print nothing, leave names undemangled, or report an error while exiting 0; and code that fails to compile only for iOS. A read-only review found the gaps the first version of the check had (every kind of dependency but a plain one, printing, paths, an unanchored comment filter, a silent grep error, a type-check called a build); those are the cases above.

## Binding

Step 3, part 2: [`client-binding`](../../Experiments/PersistentTerminal/client-binding), the C functions an app calls ([header](../../Experiments/PersistentTerminal/client-binding/include/kajo_client.h)), over the client core. All its `unsafe` code is in `lib.rs`: reading the app's strings, checking and taking the descriptors it is handed, ignoring SIGPIPE, shutting the socket down at close, and freeing answers. The real-host tests call the C functions from Rust: the test starts the relay and hands its pipes over, and the binding starts nothing. An app on its own would have to start a relay for a terminal on its own Mac, which proof 6 forbids; how the Mac app reaches a host is part 3's question.

| Case | Test | What it does not establish |
|---|---|---|
| Measured: through the binding, an app sees what `kajo terminal watch` sees at the same host sequence: status, sequence, size, cursor, text and widths, with a wide character and a combining accent kept as written. | `through_the_binding_an_app_sees_…` | A native app: no Swift calls it yet. |
| Measured: it takes control, submits, and gets a written receipt matching the host's count; it keeps control past the relay's 5 s lease because it renews every 2 s; it releases; a submission after that is refused and writes nothing. | `through_the_binding_an_app_takes_control_…` | |
| Measured: with a program that never reads and its input queue full, the relay is killed right after a submission. The app is told "may have been sent", then disconnected, and the host's count does not grow. | `through_the_binding_a_submission_cut_…` | That the owner never took the request: with the queue full the count stays the same either way. The design's two controlled cuts, over SSH, are part 4. |
| Verified with a stand-in relay on a socket pair or pipes: bad requests get an error, never a crash: not JSON, no descriptors, descriptor numbers that name nothing open (left alone), a missing, wrong or 5 MiB handle (the descriptors are taken and closed, and the far end sees the end); a refusal arrives with the host's text cleaned of control characters; a receipt for another submission is ignored; a relay without receipts turns Send off; text with control characters is never sent; a submission whose write fails is accepted and then "may have been sent"; a receipt arriving with the queue full is still delivered, and an overflow with a submission outstanding reports it "may have been sent"; a reused id's earlier receipt is reported as a repeat; a new submission is refused until the previous receipt is read, so unread receipts never pile up; a renewal that cannot be sent ends the session; an app that leaves events unread gets exactly the first 256, then the screen marked lost, then disconnected; closing returns at once while a write is stuck, on one socket and on pipes; closing on one socket ends the connection for both ends. | `client-binding` unit tests, also in the repository gate's `client-binding` task | |

Each of these was broken once on macOS and a test failed: closing without shutting the socket down (two tests failed at their 5 s deadline instead of hanging), forgetting the outstanding submission when the connection ends, no limit on unread events, host text keeping control characters, ignoring an older relay's refusal of `FEATURES`, and no renewal (control lapsed after 5 s). After the review: no limit on the handle (the 9,000-byte attachment blocked forever on a stand-in that never reads; 5 MiB crashed), no check that a descriptor is open (crashed), checking the handle before taking the descriptors (they stayed open), close waiting for the write side (the pipe test), and a failed write answered with an error.

Found while building: closing a session that reads and writes one socket left both ends waiting for each other forever; closing now shuts the socket down. The first version of the screen test failed about half the time because its helper dropped a screen that arrived just before the role event; the helper now keeps the latest screen, as an app does. The unit tests' helper assumed the same order and failed once in a full run; the binding promises no order between the first screen and the role, and the helper now takes either. After that, the unit tests passed 20 runs in a row.

Found by the read-only review: a handle over 4 MiB, or a descriptor number naming nothing open, crashed the app; after an error from open the app could not tell whether it still owned its descriptors; close could wait forever behind a write to a relay that stopped reading; and a submission whose write failed was answered with an error and also reported "may have been sent". All four are fixed as described in the header. `sykli review` then found four more, all fixed; the first three are tested, the last checked by reading only (a thread that fails to start cannot be provoked in a test): a full event queue could drop an accepted submission's receipt or end the session without saying what became of it; a reused id's earlier receipt looked like a new write, because the host's repeat flag was dropped; a failed renewal stopped renewing silently, so an app could go on showing control it had lost; and if the second thread failed to start, the first could keep a shared socket open after the error. Its next review found that receipts, by escaping the limit, could pile up without bound for an app that keeps submitting without reading; a new submission now waits until the previous receipt is read.

Not built: reattaching within one session, so the design's "result from a superseded attachment" case waits for it; a closed session's id is forgotten, so nothing more from it reaches the app.

## Mac app

Step 3, part 3: [`client-app`](../../Experiments/PersistentTerminal/client-app/main.swift), a small Mac app in Swift over the binding's static library, shipped nowhere (`make client-app`, also the repository gate's `client-app` task). Its native view paints the latest screen ([Painting the screen](#painting-the-screen)). It starts no program: whoever launches it hands it a relay's output and input as its standard input and output (in the test, the test starts the relay), or, since part 4b, it reaches the host over SSH itself ([Mac app over SSH](#mac-app-over-ssh)).

| Case | Check | What it does not establish |
|---|---|---|
| Measured on macOS: in its self-test the app observes, takes control, submits, gets a written receipt matching the host's count, waits 1.5 s of quiet, draws the screen off screen, and releases; the roles it saw were observer, controller, observer. The empty view drew no pixels and the screen drew some, and the rows and host sequence it drew are what `kajo terminal watch` sees, the command it typed included. | `a_native_mac_app_takes_control_…` (macOS only; `make persistent-test` builds the app first) | A window a person sees: the view draws into a bitmap. That the drawn pixels spell the rows: only that the screen drew some and the empty view none (what the pixels show is in [Painting the screen](#painting-the-screen)). An iPhone: there is no iOS SDK here. How the app would reach a host without someone else starting the relay: see [Mac app over SSH](#mac-app-over-ssh). |
| Verified: the app's binary imports none of `posix_spawn*`, `fork`, `vfork`, `forkpty`, `exec*`, `system`, `popen` (any `$`-suffixed variant), `NSTask` (Foundation's `Process`), `NSUser*Task`, `NSAppleScript`, `NSWorkspace`, `dlopen`, `dlsym`, `NSClassFromString`, `objc_getClass`, `objc_lookUpClass`; a binary that does is never put in place. | `make client-app` | A program started by a route not on that list: the list is a guard, not a proof. |
| Measured on macOS: when the submission ends the shell (`exit`), the self-test cannot finish and says so, and its report still carries the written receipt; the host counted the 5 bytes. | `the_mac_app_reports_its_receipt_…` | |

Found while building: linked plainly, the app imported `posix_spawn`, `fork` and `execvp`, brought along unused by the Rust standard library inside the binding's static library. Linking with dead-code stripping removes them, and the binary shrinks from 1.8 MB to 735 KB.

Each was broken once on macOS and failed: linking without dead-code stripping, the app using `Process` on a path it runs, and the app calling `forkpty` all refuse the build and leave no app in place (a `Process` only in code nothing calls is stripped, and rightly passes); a view that ignores the screens it is given, and one that draws no text, fail the real-host test; a pattern `grep` cannot run fails the build and leaves no app; a report that drops the receipt on an error fails its test.

Found by the read-only review: the first version reported the view as drawn whenever a bitmap existed, so a view that drew nothing passed, and it reported rows taken after drawing; the import list missed `forkpty`, `NSUserUnixTask`, `exec` variants and suffixed names; a refused binary stayed in place; the quiet wait was 0.5 s, shorter than `watch`'s; and the repository gate never built the app. All are fixed as above. `sykli review` then found that a connection ending after the receipt made the self-test report only its error, dropping the receipt, and that an error from `grep` itself would have passed the import check; both are fixed and tested.

## SSH route

Step 3, part 4: [`client-ssh`](../../Experiments/PersistentTerminal/client-ssh/src/lib.rs), an SSH client in the app's own process, with russh 0.66.1 and only its ring backend. Yair approved it on 12 December 2026, on these figures:
- 74 crates, all under permissive licences;
- no advisory against any of them in `cargo audit` that day;
- about 1.3 MB.

The binding uses it when built with its `ssh` feature: `open` takes an `ssh` route instead of descriptors, and a request carrying both is refused. The client:
- accepts only the pinned ed25519 host key;
- authenticates only with one unencrypted ed25519 key file;
- requests no forwarding, and refuses every channel the host opens;
- runs one command through the host's login shell: the relay.

The relay's output and input reach the binding as a pair of pipes. When the app hangs up (the binding does whenever a session is closed), a command that has not ended after a 2 s grace is given up anyway; ending the input does the same, once the connection has taken the input written before it (taken, not necessarily sent; a host that stops reading can keep it from being taken).

The tests run a real `sshd` as this user on a local port: OpenSSH 10.5 on macOS, 9.6 on Linux. It reads none of the machine's `sshd_config` and no `~/.ssh/rc`, and uses host and client keys made for the test. A proxy between the client and `sshd` can hold either direction or cut the connection. The relay command first leaves a marker file, so a test can tell whether the host ran anything.

| Case | Test | What it does not establish |
|---|---|---|
| Measured: a host whose key is not the pinned one is refused ("not the pinned one"), and a host that refuses the client's key is reported as such; in both, the host ran nothing (no marker). | `the_ssh_route_refuses_…`, `the_ssh_route_says_so_…` | A host-key change mid-connection; RSA or NIST-curve keys, which this build does not support. |
| Measured: over SSH the binding observes, takes control, submits with a written receipt matching the host's count, and releases; its screen is what `watch` sees at the same sequence. | `over_ssh_an_app_sees_the_screen_…` | Another machine or a real network: `sshd` and the host are on this machine. |
| Measured: the design's two cuts. Held on its way to the host and then cut, a submission is "may have been sent", the host counted nothing, and the command never ran. Held on its way back after the host wrote it, then cut: "may have been sent", the host counted it once, and the file holds one copy. Afterwards a new session, opened observing, submits nothing. | `over_ssh_a_cut_before_…`, `over_ssh_a_cut_after_…` | That an app never resends after reconnecting: the binding has no reconnect to resend from; the Mac app's reconnect after these two cuts is under [Mac app over SSH](#mac-app-over-ssh). A cut noticed only by keepalives (here the proxy closes the connection); a phone switching networks. |
| Measured: once the app ends the input (a command that ignores the end of its input), or hangs up (a host that never reads input still waiting to be sent), the output ends after at least 1 s and within 6 s; the grace is 2 s, and the SSH disconnect follows. The binding hangs up whenever a session is closed; closing the input alone cannot start the grace while earlier input is stuck. | `closing_the_input_ends_the_connection_…`, `hanging_up_ends_the_connection_…` | |
| By reading only: no forwarding is requested, and every channel the host opens is refused; certificates are never accepted. | | A host that opens a channel: OpenSSH opens none unless asked. |

Each of these was broken once on macOS and a test failed:
- accepting any host key;
- a cut connection that never ends the output (both cut tests);
- the test's own proxy holding nothing (both cut tests: the held submission then ran, or its receipt arrived);
- no giving up after the grace;
- a command that leaves no marker (the test that relies on it);
- descriptors and a route accepted together;
- hanging up that starts no grace (both grace tests).

`cargo audit` of the whole lock file, with the advisory database of 12 December 2026, flags 3 advisories against `serde_json` 1.0.154, fixed in 1.0.157, and marks `serde` 1.0.229 yanked. Both were pinned by `kajo-host` before this route existed. Pull request 68 moved those pins to `serde_json` 1.0.157 and `serde` 1.0.230.

Found by the read-only review, all fixed as above:
- the audit claim covered only the SSH crates;
- descriptors sent with a route were ignored and left open;
- channels the host opened were accepted, then dropped;
- a command that ignored the end of its input kept the connection open;
- the refusal tests checked only the error text;
- the test `sshd` read this machine's configuration.

`sykli review` then found that the grace began only once queued input was sent, so a host that stopped reading input kept the connection forever. Hanging up now starts the grace whatever is queued, and the test proxy stops accepting once cut.

The tests need `/usr/sbin/sshd` and `ssh-keygen`, which both machines have. The Mac app uses this route since part 4b ([Mac app over SSH](#mac-app-over-ssh)).

## Mac app over SSH

Step 3, part 4b: the small Mac app reaches a host itself, over SSH in its own process. `make client-app` now builds the binding with its `ssh` feature, and the app's self-test takes `--ssh ADDRESS USER KEY_FILE HOST_KEY_FILE COMMAND`.

With the SSH client inside, the app is about 2.98 MB (the exact size varies with the build folder's path), against 735 KB without it. The SSH client's C and assembly are built for the app's macOS 14, so linking gives no warning. Its imports still include none of the refused process-starting or dynamic-lookup functions.

| Case | Check | What it does not establish |
|---|---|---|
| Measured on macOS against the test `sshd` of the SSH route: the app, its standard input and output pointed at `/dev/null` and unused, observes, takes control, submits, gets a written receipt matching the host's count, draws the screen, and releases; what it drew is what `watch` sees at the same sequence. | `ssh_route::the_mac_app_over_ssh_…` (macOS only) | Another machine. |
| Measured on macOS, the design's two cuts through the test proxy, with the app waiting 1.5 s between taking control and submitting (`--wait-before-submit`, a test's window, opened when the app prints that it has heard it has control): its submission held on the way to the host and then cut, or held on the way back after the host wrote it and then cut. Both times the app reported "may have been sent" and reconnected through the proxy as an observer whose screen was live; a second later the host had counted nothing (the command never ran) or the submission once (one copy in the file). The first cut shows that nothing the app sends after the cut is written: the host never got the submission, so a resend that takes control again would write, whatever its id. A resend made without taking control would be refused by the host for lack of control, and these tests cannot see such a refused attempt. The second shows the host writes nothing again: a resend with a new id fails it too, but a resend with the same id passes, because the host answers a repeated id with its earlier receipt (decision 2 of the input receipts). Broken once each: an app that resends with a new id after reconnecting fails both tests; one that resends with the same id fails the first and passes the second; one that does not reconnect, and a proxy that holds nothing, fail both. | `ssh_route::the_mac_app_after_a_cut_…` (two, macOS only) | A silent loss (no connection close): see below. An app that keeps its session after reconnecting; the self-test reconnects once and stops. |
| Measured once, across the VM boundary ([log](results/mac-app-over-ssh-to-linux.log)): the app on this Mac, over SSH through Lima's port forward to the VM's OpenSSH 9.6 (run unprivileged with keys made for the run), to `kajo-host` built in the VM. The roles were observer, controller, observer; the receipt said written, 21 bytes; in the VM the file held `vm`, the host counted 21, and `watch` saw the same text at the same sequence (3) as the app drew. | the log | Two separate machines on a real network, a cut on that path, a phone. A run by hand, not a gated test. |

The first attempt at the VM run lost the text's trailing newline in the shell that started it, so the command was typed but not entered (receipt written 20, host count 20, no file). The log records it, and the run was repeated on a fresh terminal. That attempt's self-test would itself have reported success: only the checks in the VM showed that nothing ran.

After a cut the app never sends a submission again. If its receipt says "may have been sent", over SSH it reconnects, observing, and reports that session's role and first screen. After a silent loss, its self-test's 10 s wait for a receipt ends before SSH keepalives notice (about 30 to 40 s), so it reports a timeout, no receipt, and does not reconnect.

## Painting the screen

Toward step 4: the terminal view the iPhone app will use, built and measured on the Mac first. The client core groups each row into runs of cells that look alike ([`view::runs`](../../Experiments/PersistentTerminal/client-core/src/view.rs)); the binding's screen event carries them as `lines` ([header](../../Experiments/PersistentTerminal/client-binding/include/kajo_client.h)); the Mac app paints them with [`Screen.swift`](../../Experiments/PersistentTerminal/client-app/Screen.swift), which uses Core Graphics and Core Text only, so an iPhone app can build the same file.

- **Kajo Ink** (the `KAJO` preset of `rust/theme.rs`): the `#191816` ground, Paper text, a Signal cursor block for the controller and a Signal outline for an observer, who cannot type.
- **Styles:** bold, italic, faint, inverse, invisible, the five underline styles, strikethrough and overline. Blink is painted steady.
- **Shapes, not glyphs,** for box-drawing lines (light, heavy, dashed, rounded corners, half lines), block elements and shades, and the four Powerline wedges, so lines join across cells and rows whatever the font. Double lines still come from the font.
- **Wide and combined graphemes** are placed as units; everything else comes from the font or the system's fallback.
- **Colours** are those the host resolved, with Kajo Ink's palette ([Kajo's colours on the host](#kajos-colours-on-the-host)). The checks take each colour from what the host sent.

The live test checks only some of these in pixels (below). The rest (bold, italic, faint, the other four underline styles, strikethrough, overline, heavy and dashed lines, half lines, shades, quadrants, the solid wedges) were looked at in a demo screen's picture, not tested.

Speed comes from three things. Each row is an image of its own, kept until the row changes, so a changed row repaints one row; on a phone each image can be a layer. Glyph lookups and fallback fonts are cached. And the painter warms its fonts before connecting, so the first screen arrives to a warm painter.

| Case | Check | What it does not establish |
|---|---|---|
| Measured on macOS, five runs ([log](results/phone-view.log)): the app takes control, submits a script that prints its test rows and leaves the cursor on a hidden letter while the shell sleeps, then saves the screen as the controller and as an observer see it. In the pixels: the ground is Kajo Ink; some pixels of `RED` are the colour the host sent; two blue cells are entirely blue; a full block fills its cell; `界` is painted and the letter after it is in its own cell; a vertical line runs through two rows with no gap; a rounded corner starting a row is Paper; an outlined wedge is its own green; an inverse letter is mostly Paper; an underline crosses two cells; the cursor is a solid Signal block for the controller, with the hidden letter not showing on it, and for an observer Signal at its edge and ground at its centre. | `the_mac_app_paints_…` (macOS only) | An iPhone, its screen scale (3×) or its processor. A window a person sees: the view paints into bitmaps. Fonts other than SF Mono 13 pt. |
| Measured, same runs, an 80 × 24 screen: the test's own screen (five rows of content) from nothing in 0.75 to 0.78 ms (p50; p99 at most 1.7 ms); a dense screen, every cell a letter with styles and colours mixed, from nothing in 1.55 to 1.58 ms (p50; p99 at most 3.0 ms); both must stay within one 60 Hz frame (16.7 ms, p50) to pass. One changed row, a letter added in process to the last screen and taken away again, repainted one row of 24, in 0.16 to 0.17 ms (p50). Each screen as it came from the host, from its JSON (decoded, read and painted), at most 1.5 ms; the warm-up 3.3 to 4.0 ms. From the submission to the first newer screen, painted: 2.8 to 3.3 ms, with the relay on the same Mac. | the same test | A key typed at the host: the one-row figure is a repaint in process. The binding's own building of each screen's JSON. A screen from unrelated output that is on its way when the submission is made can end that timing early: the app takes the screens already waiting, but not one still in transit (the test's terminal is otherwise idle). Time to the display (the screen's own refresh is not included), a network, a phone. |
| Measured on macOS: with the cursor moved back onto a full block, the controller's block is still mostly Signal; on a lower half block it is Signal above and ground below, the block showing through; an unassigned character (U+0378) is not painted blank. | `the_mac_app_cursor_shows_…` (macOS only) | Characters no font has at all: on macOS the system's LastResort font supplied a glyph for every one tried (U+0378, U+0590, U+E000, U+1FBFF, U+F0000, U+10FFFD), so the painter's outlined box for a missing glyph is a guard that was not reached. |
| Verified: runs join alike cells and split at any change of style, colour or background; empty unstyled cells have none; wide and combined graphemes are units; the binding sends `fg`, `bg` and `flags` only when set. | `runs_join_…` (client core), the binding's screen checks | |

By hand, in a fresh app process, the first screen took 33.5 ms before the warm-up and 7.9 ms after it; timing the painter alone found the first bold text at 8.7 ms and the first CJK character at 7.5 ms.

Found while building:
- A grapheme drawn as a unit moved Core Text's text position, and the next glyphs were drawn from there: `é` after `界面` landed 33 columns to the right. Glyphs are now drawn from a reset position, and the test's letter after a wide character catches it.
- Box lines first took the font's underline thickness, one pixel at 2×, so heavy lines were 2 px; they are now an eighth of a cell (1 pt light, 2 pt heavy).
- The first measure of submission to screen waited to see the command's echo, which a command that clears the screen can replace before the app reads it; two of three runs failed. It now times the first newer screen.

Found by the read-only review, and fixed with a check that failed first:
- Rounded corners and outlined wedges are stroked, but only the fill colour was set: a corner starting a row came out black, and a wedge took the previous run's colour.
- The controller's cursor block dropped the invisible flag and showed hidden text in the ground colour.

`sykli review` then asked to look at three more, all addressed:
- The controller's block on a full block (`█`) was covered by the block itself, drawn in the ground colour, and the cursor vanished. Block elements under the cursor are no longer redrawn on it; the new test failed before the fix.
- A screen already waiting when the submission was made could end the submission-to-screen timing early. The app now takes every waiting screen before it submits. No test forces a waiting screen.
- A character with no glyph anywhere would be blank; such a cell now gets an outlined box. On macOS this was not reached (above).

A second `sykli review`, again nothing blocking:
- The first fix left every block element off the cursor, so a progress bar lost its shape there. Only a full block is left off now; the lower half block check failed before this.
- The time for each screen as it came started after its JSON was decoded; it now includes decoding. The binding's building of that JSON is still not included.
- A screen in transit when the submission is made can still end the submission timing early; this is stated as a limit above.

It also found that the docs claimed more than the test checked, that "under a millisecond" rested on a mostly empty screen (hence the dense screen), and that a binding sending a unit wider than two cells or a screen past 4,096 columns could crash the painter; such runs are now refused and such screens clamped, and a bitmap that cannot be made paints nothing.

Each was broken once on macOS and failed its check: glyphs drawn without resetting the text position, `│` drawn by the font, an observer's cursor painted solid, a row cache that never keeps a row, no background fill, another ground colour, a yellow cursor, a 20 ms pause in each paint, the host's colours ignored, a full block an eighth short, no submission-to-screen time, an outlined wedge in the text colour, inverse ignored, no single underline, and units not drawn all fail the live test, as did the corner, the hidden letter, the full block and the half block under the cursor before their fixes; runs that join cells of different colours fail the core's test; a binding that drops colours fails its screen check.

## The phone app

Step 4, first slice: the Mac app's self-test in an iPhone app. The self-test, its session, its measurements and the screen model moved from the Mac app into [`SelfTest.swift`](../../Experiments/PersistentTerminal/client-app/SelfTest.swift), which uses no AppKit or UIKit; the Mac app keeps an NSView, and [`phone-app`](../../Experiments/PersistentTerminal/phone-app/main.swift) is a scene-based UIKit app (`app.kajo.phone`, iOS 17 and later) that runs the same self-test on a thread of its own and paints with the same painter into a UIView. It reaches the host over SSH in its own process. `make phone-app` builds the binding for `aarch64-apple-ios-sim`, applies the Mac app's refused-imports guard and signs the app ad hoc for the simulator; the repository gate's `phone-app` task builds it. `make phone-test` runs the live test below.

| Case | Check | What it does not establish |
|---|---|---|
| Measured in the iOS simulator, three runs ([log](results/phone-app.log), [screenshot](results/phone-simulator.png)): the phone app, installed in an iPhone 18 Pro simulator on iOS 27.2, reaches a local `sshd` over SSH in its own process, observes, takes control, submits, gets a written receipt matching the host's count, paints the screen in its UIView and releases; the roles were observer, controller, observer; the file holds what the command wrote; what it drew is what `watch` sees at the same sequence, the command included; its view is the painted screen's size plus its margins, so the scroll view reaches every column and row. A screenshot of the simulator taken while the app holds its window shows, below the header, a screen mostly Kajo Ink with Paper text and Signal (the observer's cursor outline). | `ssh_route::the_phone_app_in_the_simulator_…` (ignored; `make phone-test`) | An iPhone: the simulator runs this Mac's processor, so the paint times (a whole screen 0.76 to 0.82 ms p50, a dense one 1.52 to 1.71 ms, one row 0.16 ms, submission to screen 4.2 to 5.3 ms) say nothing about a phone's. A network other than this Mac's loopback. Signing for a device, the Keychain, host-key confirmation, a composer: later slices. Not in the repository gate, which only builds the app. |
| Measured in the iOS simulator, on an M4 Pro: the terminal screen itself, over SSH, while a relay holds everything the app sends. Beside a program that keeps printing, a send that gets no receipt is answered once, after 10.2 s ("May have been sent … it is not sent again"); the draft can be edited meanwhile and stays. The next connection hangs before its first screen, gives up, and a later one attaches as an observer and sends nothing. Going Back while control is asked for takes 0.5 s and frees the screen; what was held is then passed on to `sshd`, the connection ends, nothing is typed, and nobody has control. In four runs the main thread was away for at most 31 to 55 ms. The app's memory went from 40 to 20 MiB, once the program had stopped. | `make phone-test` | A real iPhone or network, a longer run, and why the memory fell. What was held is encrypted, so only its length is counted: that the host read a request for control in it is not shown. The relay holds bytes; a write that blocks in the app is tested only in `ActionLane` by itself. |
| Verified: the app's binary imports none of the refused process-starting or dynamic-lookup functions; the gate's `phone-app` task builds it with Swift warnings as errors, for the simulator and for an iPhone. | `make phone-app phone-device` | The same as for the Mac app: the list is a guard, not a proof. The iPhone build is not signed and has never run on one. |
| Verified: after the refactor the Mac app's seven tests pass unchanged, and its exit codes and ink counts are the same (the reviewer compared the old and new ink counts on a blank and a painted view); its usage text gains `--hold MS`, shared with the phone app. | the Mac app's tests | |

Found while building: the first version copied the canvas into an image after every paint, so a view on another thread could draw it; that added about 0.6 ms to each screen in the Mac app's paint test (three runs, against 0.7 ms before). A view now takes the image when it draws, under a lock, and the per-screen time is back where it was.

Found by the read-only review, all fixed: the phone test had no deadline and could hang with `sshd` running (it now stops the app after a minute); a UIView could be freed off the main thread (the app keeps every view it makes); the simulator choice took the oldest runtime with no iOS 17 minimum, and the report parsing could be fooled by a stray JSON line. Then the first screenshot run found the view was never shown: it was made before the window's scene connected. It now waits for the window, and the screenshot check, which failed first, passes.

`sykli review` then blocked on one more: the view kept a fixed 800 × 420 frame, which also set how far the scroll view reaches, so a large host screen (up to 160 × 60) had columns and rows the phone could not pan to. The view now takes the painted screen's size, and the test checks it; with the frame left fixed it failed (800 × 420 against 652 × 384). From the same review: a reconnect paints into a new view, so an app shows the new session; each screenshot command runs under its own 10 s limit.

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

### Three busy owners, one stalled observer each (#104)

Apple silicon, release build, [samples](results/mac-owner-soak.csv). Run
`cargo test --release --locked --manifest-path Experiments/PersistentTerminal/Cargo.toml -p kajo-host --test lifecycle concurrent_owner_soak -- --ignored --nocapture`
with the pinned VT library. Each owner ran `yes`, dropped its unread viewer
by the first sample, confirmed 120 four-byte submissions (480 bytes), then
stopped during the flood. Times are local submission → receipt, not display
latency or proof that the foreground program read the bytes.

| Owner | RSS KiB at ~0.5 → 61 s | PTY bytes at last sample | receipt p50 / p95 / max µs | stop ms |
|---|---:|---:|---:|---:|
| 0 | 5152 → 5056 | 2609227706 | 136 / 1294 / 15132 | 163 |
| 1 | 5120 → 5072 | 2610215486 | 120 / 1378 / 10582 | 117 |
| 2 | 5040 → 5024 | 2618250518 | 126 / 566 / 4593 | 90 |

The owner polls calls between PTY batches (256 KiB threshold or 2 ms
collecting, not a deadline on parsing). Queues: 32 PTY events, 64 calls,
four packets per viewer. A pending reply shortens the normal ten-second
idle wait. The [ID budget](../input-receipts.md) is independent of the 64
receipts. This minute-long stress sample does not establish days-long
retention or physical input latency; the next section counts idle wakeups.
The lifecycle fixtures simulate interrupted publication on disk.

### Four quiet owners for 75 minutes (#104)

M4 Pro, macOS 27.2, on AC power with sleep held off, release build of `f4dc9a9`
(#171, whose hosted loop is the default branch's), 80 × 24,
[one sample a minute](results/mac-owner-idle.csv) from `proc_pid_rusage`. Two
owners held an idle `/bin/sh`; two ran `while :; do date; sleep 1; done`. A
viewer is `kajo-host watch`; the stalled one and its relay were stopped with
SIGSTOP after a second and never read again.

| Owner | Memory footprint KiB at start → 20 min → end | CPU per minute | Wakeups per minute |
|---|---:|---:|---:|
| Idle, no viewer | 1408 → 1408 → 1408 | 0.1 ms | 6 |
| Idle, one viewer | 1648 → 1648 → 1648 | 0.1 ms | 6 |
| A line a second, one viewer | 1696 → 2624 → 2624 | 8.7 ms | 59 |
| A line a second, stalled viewer | 1664 → 2496 → 2496 | 2.8 ms | 59 |

Wakeups are the counter `ri_interrupt_wkups`. Six a minute for an idle owner fits
the ten-second wait above, and 59 fits one for each line; the counter does not say
what caused any of them. The footprint of the two busy owners grew for 20 minutes
and then stayed within 16 KiB for the other 55, with the stalled viewer too.
Afterwards each stop took 22 to 41 ms and each remove 12 to 17 ms.

Rates leave out the first minute. Resident size is in the samples but moves with
what else the machine does. The run does not show days, a full history (the busy
owners wrote about 4,400 short lines), the host's viewers and relays, battery
use, Linux, or whether the host still counted the stalled viewer at the end.

### What one screen costs a native viewer (#99)

`make screen-costs`, M4 Pro, macOS 27.2, release builds, 120 × 40 cells, Menlo 13 at
2×. The binding builds 221 screens for each case and writes them to a file, and the
viewer's own decoder and painter then read that file. The first 20 are left out.
Medians, in µs:

| Text | Work | Sent | JSON bytes | Binding | Decode | Paint | Show |
|---|---|---|---:|---:|---:|---:|---:|
| Plain | Typing | every row | 15,188 | 9 | 90 | 150 | 560 |
| Plain | Typing | changed rows | 577 | 1.2 | 11 | 82 | 560 |
| Plain | Cursor only | changed rows | 204 | 0.8 | 8 | 30 | 560 |
| Plain | Scrolling | every row | 15,188 | 9 | 89 | 800 | 575 |
| Styled | Typing | every row | 26,988 | 37 | 425 | 120 | 570 |
| Styled | Typing | changed rows | 872 | 1.9 | 20 | 106 | 560 |
| Styled | Cursor only | changed rows | 204 | 0.8 | 7 | 25 | 525 |
| Styled | Scrolling | every row | 26,988 | 37 | 430 | 780 | 575 |

Blocks allocated and KiB asked for, the same in every run:

| Text | Work | Sent | Binding | Decode | Paint |
|---|---|---|---:|---:|---:|
| Plain | Typing | every row | 193 / 71 | 142 / 26 | 83 / 18 |
| Plain | Typing | changed rows | 36 / 6 | 24 / 12 | 83 / 18 |
| Plain | Scrolling | every row | 193 / 71 | 145 / 27 | 323 / 50 |
| Styled | Typing | every row | 754 / 225 | 221 / 144 | 153 / 25 |
| Styled | Typing | changed rows | 50 / 9 | 26 / 15 | 153 / 25 |
| Styled | Scrolling | every row | 754 / 225 | 222 / 144 | 393 / 57 |

"Every row" is what a viewer without a screen gets. When every row changes, the
binding sends that by itself, so scrolling costs the same either way.

In the apps, decoding and painting run on the reader's thread. "Show" is the main
thread's part, copying the finished canvas into the view, and it does not get cheaper
for one changed row. Copying only that row took about 110 µs in a trial. That is not
built: it would save under half a millisecond of a 16.7 ms frame here. The measurement
runs all three in turn on one thread, so it does not show them waiting for each other.

Block counts come from a counting allocator in Rust and from the `malloc_logger` hook
in Swift, so they include Foundation and Core Text but not memory taken directly from
the kernel. Times moved by up to 15% between three runs. A paint costs more when the
screen before it was shown: without showing, scrolling took 390 to 450 µs to paint. The
run shows neither an iPhone, a GPU nor the time until the screen lights up.

### A Ghostty tab beside a VTE tab on Linux (#94)

Both kinds of tab in one Linux app, `make ghostty-desktop` at `68546a0`, opened the same
way: a window with one VTE shell, then **New Shell** or **New Ghostty Shell** chosen in
the command palette. The clock starts at Return, or at a key, and stops when a pixel of
the window has the new colour. (**New Shell** has since become the Ghostty one in that
build, and **New VTE Shell** the other.) Medians and 95th percentiles in milliseconds, from
[run 1](results/linux-tabs-1.raw) and [run 2](results/linux-tabs-2.raw), where the
engines took turns:

| | Tab | Samples a run | Run 1 | Run 2 |
|---|---|---:|---:|---:|
| First output of a new tab | VTE | 6 | 38.6 · 54.7 | 42.5 · 47.0 |
| | Ghostty | 6 | 35.2 · 35.8 | 32.1 · 35.4 |
| Echo of a key | VTE | 300 | 18.4 · 26.8 | 19.5 · 27.9 |
| | Ghostty | 300 | 6.3 · 10.3 | 6.3 · 10.5 |

The program in the tab repaints 18 rows for each key, so this is not the time of one
typed letter. It also asks its terminal for its name, and the run stops if the wrong
engine answers: a first comparison of two separate apps had timed VTE twice.

This was Ubuntu 24.04 arm64 with GTK 4.14.5 and VTE 0.76, in a virtual machine on an
M4 Pro, under Xvfb and without a GPU. It says how the two compare there, not how long
either takes on a real screen. Wayland, output floods and lasting shells were not timed.

**On a PC (x86_64) the echo of the two is about the same.** On 27 December 2026, the
same comparison at `5e46544` on an Intel Core i7-11800H with Fedora 45, GTK 4.24.2 and VTE
0.84.3, again under Xvfb and without a GPU. GTK's own choice there was its GL renderer
in software; the last two runs asked for `GSK_RENDERER=cairo`. Median · 95th
percentile in milliseconds:

| | Tab | GL [1](results/linux-tabs-x86-gl-1.raw) | GL [2](results/linux-tabs-x86-gl-2.raw) | GL [3](results/linux-tabs-x86-gl-3.raw) | Cairo [1](results/linux-tabs-x86-cairo-1.raw) | Cairo [2](results/linux-tabs-x86-cairo-2.raw) |
|---|---|---:|---:|---:|---:|---:|
| First output of a new tab | VTE | 38.5 · 50.3 | 41.1 · 47.4 | 38.9 · 51.7 | 36.9 · 39.9 | 35.4 · 41.5 |
| | Ghostty | 40.0 · 59.4 | 46.4 · 53.8 | 49.2 · 52.6 | 30.0 · 36.2 | 29.7 · 34.2 |
| Echo of a key | VTE | 19.3 · 23.4 | 19.1 · 23.1 | 19.0 · 22.7 | 16.5 · 21.4 | 17.2 · 21.1 |
| | Ghostty | 21.0 · 30.3 | 20.4 · 24.5 | 20.4 · 24.7 | 17.1 · 21.2 | 16.6 · 20.9 |

So the threefold lead in the VM is not a property of the engine alone. Why it is
missing here is not known: GTK, VTE, the processor and the renderer all differ. Other programs, a
virtual machine among them, ran on the PC meanwhile (load 2.6 to 4 of 16 threads).

**After #207**, which lets a Ghostty tab wait up to 3 ms for the answer to a key, the VM ran
the comparison again at `6480dbc`, taking turns with the same build without that wait. Echo
of a key, median · 95th percentile in milliseconds:

| | With the wait ([1](results/linux-tabs-207-1.raw), [2](results/linux-tabs-207-2.raw)) | Without ([1](results/linux-tabs-before-207-1.raw), [2](results/linux-tabs-before-207-2.raw)) |
|---|---:|---:|
| VTE | 18.4 · 24.1, 18.4 · 26.0 | 17.5 · 23.2, 17.7 · 23.5 |
| Ghostty | 4.1 · 7.1, 5.5 · 11.0 | 4.6 · 13.6, 5.5 · 12.0 |

The wait changes little here. On the PC under Wayland it took a typed letter from 18 to
4 ms (#207). The PC's X11 runs above have not been repeated.

### Stock engine or a fork of it (#108)

**Recommendation: stay on the stock libghostty-vt**, since nothing measured so far needs
a patched one. None was built. A
change to it would be worth keeping if it did one of these, a bar set on 26 December
2026 with the times of #119 already known:

- save 1 ms at the 95th percentile between a key's echo and the painted screen, quiet
  or during a flood;
- add something the workbench needs that the public C API cannot give.

**Typing.** One changed row at 120 × 40, medians in µs, M4 Pro, release builds. The
first four are from the ignored test `projection_stages`, the rest from `make screen-costs`:

| Step | Whose | Time |
|---|---|---:|
| Parse the bytes | engine | 0.05 |
| Read the changed row | engine and adapter | 1.8 |
| Encode, send to the viewer's copy | Kajo | 0.5 |
| Prepare the rows | Kajo | 1.1 |
| Build and encode JSON | Kajo | 1.2 |
| Decode it | Kajo | 11 |
| Paint | Kajo | 82 |
| Show, on the main thread | Kajo | 560 |

The engine has about 2 of 660 µs. At the 95th percentile its two steps take 2 µs for a
typed key and 70 µs when every row changes, so on a quiet terminal no change to it can
take 1 ms off this work. Whether a picture makes the next display refresh can still turn
on less, and that is not measured. Sockets, thread hand-overs and the display are not in the table and would only
make its share smaller. Reading only changed rows through the public API already took
that step from 66 µs to 2.

**Floods.** The ignored test `flood_stages` sends 32 MiB from `cat`, median MiB/s of ten runs, with a
screen prepared every 8 ms and nothing drawn:

| Output | Engine alone | Whole path |
|---|---:|---:|
| Lines of one letter | 133 | 109 |
| Coloured build log | 832 | 259 |

For one-letter lines the engine **is** most of the work, so a faster one would help
there. That is about 38 million lines a second, and under a flood of `yes` a submission
got its receipt after 0.13 ms (p95 up to 1.4 ms) in the soak above. A receipt says the
input was written, not that its echo was painted. That time is not measured, so for a
flood the first bar is still open. For a build log the engine is under a third of the
work.

**Capabilities.** Everything Kajo does with this engine today uses the public C API of
an unmodified build ([Rebuilt from source](#rebuilt-from-source)). Images are off by
choice, not for lack of an API.

**What each way costs to keep:**

| | A new version means | Risk |
|---|---|---|
| Stock | Qualify one library per platform and run the replay | Upstream may change the API |
| Patch sent upstream | The same, after waiting for it to be accepted | It may be refused |
| Own patches | Carry them over, build all platforms ourselves, qualify each | We answer for parser and security bugs in them |

A fork would keep the MIT notice either way. Going back to stock is a change of library
and digest as long as no Kajo code calls a function that only the fork has.

**What would reopen this:** a needed capability the API lacks, or a real program, not
`yes`, whose output or echo is held up by the engine.

Not measured: Linux, echo to paint or searching the history during a flood, the first
useful picture and physical key to display. The comparison is between stages of one build, not between two
engines.

Separate fault injection on macOS arm64 at `4c4f49a`: in a disposable
source copy only, the creator RPC recorded a checkpoint then raised
SIGKILL on itself. The unmodified CLI front end failed without returning a
handle at all six checkpoints. A second create and inspection checked:

| Interruption | Observed outcome |
|---|---|
| After staging mkdir, record write, or staging directory sync | Each list warned, marked partial and exited 4. Next create reclaimed staging. |
| Just after rename, before launch | Unknown handle survived the next create. Normal remove refused; explicit lost removal succeeded. |
| Just after owner spawn, or after receiving the owner's identity before returning a handle | The shell was running. Lost removal refused; the same PID survived. Explicit stop and cleanup followed. |

This was a one-off process interruption experiment, not a power-loss
test or a fault switch in the shipped binary.

## Reproduce

### Engine

The experimental host uses **libghostty-vt**, not Ghostty.app or a full
Ghostty surface. One headless interpreter processes PTY output even when
no window is attached. It supplies cells, cursor, modes, history and reply
bytes. Kajo owns the child, policy limits, palette, PTY writes, row encoding
and native drawing. No viewer needs the library or a second VT parser.
The [upstream license at the pin](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/LICENSE)
is MIT; preserve its copyright and permission notice in any redistribution
and those of the projects compiled into the library, which its source lists in
`deps/libghostty-vt-third-party.json`. `packaging/Ghostty-LICENSE` has them all, and
Kajo's packages install it. A new pin needs that list read again.

#### Qualification and rollback

1. Keep the last known-good host, headers and exact libraries. Check the
   archive and per-target digests below before use. Point `KAJO_VT_HEADERS`
   at the directory containing `ghostty/vt.h` (the macOS slice's `Headers`
   directory), and `KAJO_VT_LIB_DIR` at the matching library. From the repository
   root, with both variables exported:

   ```sh
   manifest=Experiments/PersistentTerminal/Cargo.toml
   cargo test --locked --manifest-path "$manifest" --lib pinned_headers -- --ignored
   cargo test --locked --manifest-path "$manifest" --lib replay_host_projection -- --nocapture
   ```

   The first test compiles C assertions for the Rust adapter's selectors,
   layouts and reply callback against the supplied headers. It is manual:
   the live build needs a qualified library, not a header install or a new
   binding generator. Audit function signatures and selector payload types
   against the same headers; the compiler cannot check a C `void *` payload.
2. Before changing the pin, capture the four `replay ` lines with the old
   adapter. Compare them byte for byte with the candidate on each target.
   They include full and dirty row frames (geometry, cursor, styles, widths,
   graphemes), mode queries, replies and history. Investigate any difference.
   For the initial extraction the old host at `47ad7b9` plus the replay test
   and the extracted host produced identical lines on macOS and Linux arm64
   (SHA-256 `c58990c1a6e51345db4ce45b38a6716354a3faf4f66620a2e423f5c4b8852b22`,
   including line feeds). On 27 December 2026 the same digest came out on Linux
   x86_64 (Fedora 45) from three versions: `47ad7b9` with the replay calls written
   for its older interface, the extraction `4f7c08d`, and `5e46544`.
3. Qualify new artifacts separately for each architecture. Change the
   revision, declarations, approved digests and provenance together under
   review. Check that a separate directory with a wrong same-named library
   fails `cargo check --locked --manifest-path "$manifest"` with
   `unverified libghostty-vt`, then run the live gate below with the real
   library. On Linux x86_64 at `5e46544`, a text file and the qualified
   library with one byte added were both refused with that message, and an empty
   directory with `provision the verified v0 test library`. Never replace a library underneath an active owner. Roll back
   by restoring the previously reviewed host and its matching artifact for
   new sessions, then repeat the checks. Do not mix revisions.

#### Pinned artifacts

Use [Ghostty revision 2f1c682bc2443198540ddf5eca5e863b65489fb5](https://github.com/ghostty-org/ghostty/tree/2f1c682bc2443198540ddf5eca5e863b65489fb5), **not current tip**. The live contract forbids reuse: a cached pass cannot substitute for testing the provisioned engine. The FFI uses that C ABI, not GhosttyKit. Research source/build instructions: [native lab build notes](../../research/native-execution/lab/remote/README.md). macOS upstream asset ID 858711838, zip SHA-256 `8d2c07e67b16354f1af6a7c83501aa3c51d66dfe9564760b25e72119d67fe130`; use the universal macOS slice. The "tip" release has since moved on and that asset ID now returns 404. Ghostty's release workflow also keeps every tip build per commit; on 11 December 2026 both pinned files were fetched from `https://tip.files.ghostty.org/2f1c682bc2443198540ddf5eca5e863b65489fb5/ghostty-vt.xcframework.zip` and `…/libghostty-vt-source.tar.gz` and matched these digests, and the macOS slice matched the digest in `build.rs`. Verify the digest whatever the source; the address is not the identity. Linux source archive SHA-256 `0bd41903000c1bb53e34fcb776880b65a4be1df8f70c5f4c6ebce4a33b3c42ef`; Zig aarch64 Linux 0.17.0 archive `9e8d11661d4ae3bd57702a3832781e23ad151dde5798e16a5ccd503f65234ff8`. Build the extracted source with `zig build -j3 -Demit-lib-vt=true -Doptimize=ReleaseFast --prefix "$scratch/prefix"`. Check [actual linked artifact digests](../../Experiments/PersistentTerminal/build.rs); a different build, even from the same revision, is unqualified. No two builds tried so far had the same file digest, but with the same compiler their code was the same; see [Rebuilt from source](#rebuilt-from-source). On 11 December 2026 the build with `libghostty-vt.so` SHA-256 `549e7781f81375a07ba811a78b472a82bd7f339464aead165da13077017e286e` was qualified, and a second fresh build gave `21b82a58a60282bc21925a021df48e8401afb8705a2abbd921327a5f98b38d78`. So the qualified artifact itself must be kept: it is installed in a private directory on the qualifying guest and backed up outside the repository. If both copies are lost, build the source again and compare its content as below; a new file digest still has to be qualified and reviewed. Missing/wrong engine is not a reason to bypass that check. Linux loads the shared object at run time: keep that directory trusted and stable. Additional CPU architectures need separately qualified artifacts. For x86_64 Linux, the build qualified on 15 December 2026 has `libghostty-vt.so` SHA-256 `1f5decc7f43865aed286b82d63a30b9cdc4afbdcf560d1a45b57ebb4e849f4af`: the same source archive, built with the Zig 0.17.0 x86_64 Linux archive (`1cbe9df9f27e6b78d14ccbca43b6703a404ef79ef1c463de901d7f088d4e2026`, as ziglang.org's index lists it) and `-j8`. It is kept the same way: in a private directory on the qualifying machine, with a copy outside the repository.

#### Rebuilt from source

On 26 December 2026 the archives above were fetched again, matched their digests and
were built in new folders with new caches, on an M4 Pro (macOS 27.2, Xcode 27.2) and
in an Ubuntu 24.04 aarch64 VM. Zig fetches further sources by the hashes in
`build.zig.zon`, so a build needs the network. The file digests differed every time.
The content did not:

| Library | Compiler | Content against the pinned file |
|---|---|---|
| macOS arm64, one build | Zig 0.17.1 | The same |
| macOS arm64, three builds | Zig 0.17.0 | 3 of 13 objects have other code; the replay lines are still the same |
| Linux aarch64, three builds in two folders | Zig 0.17.0 | The same |

**Upstream built the macOS library with Zig 0.17.1**, not the 0.17.0 used for Linux
(archive for Apple silicon `75f1bc7a1e9852f17ec9a0c1895f767c4ec56d46bc8a834920eece1d0359dd8d`).

What differs between files with the same content: the build folder's path and cache
folder names in the debug information, names of unnamed symbols, and on Linux the
version of Ubuntu's compiler package in `.comment`. To compare a library, run one of
these. The macOS one looks at the arm64 slice only.

```sh
# macOS: 109851d76aec28296b6e7712d2c9cfebfdd95897da97a378c01d5c2becc2b905
content() (
  set -eu   # stop without a digest if any step fails
  lib=$(cd "$(dirname "$1")" && pwd)/$(basename "$1"); cd "$(mktemp -d)"
  if lipo "$lib" -thin arm64 -output thin.a 2>/dev/null; then lib=$PWD/thin.a; fi
  ar x "$lib"; chmod 644 *.o
  for o in *.o; do strip -S -x -o "$o.s" "$o"; done
  shasum -a 256 *.o.s > all; shasum -a 256 < all
)
content libghostty-vt.a

# Linux aarch64: 70119739a8a82ee4a3988de1148d01487fccbf7db1be591528dbb4422a00bda7
objcopy --strip-all --remove-section=.comment libghostty-vt.so content.so && sha256sum content.so
```

`strip` and `objcopy` write the compared files, so another version of them can give
another digest: compare with the pinned file on the same machine. This does not
replace the file digest in `build.rs`, which alone decides what may be linked. x86_64
Linux was not rebuilt.

The refusals were tried on macOS: a missing file, an x86_64 Linux library under the
expected name, the right library with one byte added, and a relative path each stop the
build. `make cli` needs neither the library nor Swift, and the phone app contains no
engine symbol. A copy of the Ghostty `Kajo.app` links only system libraries; with an
empty environment, a new home and the source folders made unreadable, its host started
a shell, took a line, showed the answer, and was stopped and removed. That is one Mac
with its developer tools installed, not a clean machine, and the window was not opened.

```sh
# In each target checkout, with the verified artifact installed outside the repository:
mkdir -p .build
ln -s "$KAJO_VT_LIB_DIR" .build/persistent-vt   # clean checkout; also visible to Sykli's isolated environment
make persistent
make persistent-test
rustup target add aarch64-apple-ios   # once: the gate's client-core task builds the core for iOS
make client-core-check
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
# On Linux, with GTK/VTE, X11 development libraries, libXtst, Xvfb, xdotool and tmux.
# .build/kajo-desktop is the VTE app: make KAJO_ENGINE=vte build
rustc --edition 2024 -O "$lab/xframe.rs" -o "$out/xframe"
export FRAME_PRIVATE_XVFB=1 KPT_BINARY="$PWD/.build/kajo-host"
dbus-run-session -- xvfb-run -a "$out/xframe" "$PWD/.build/kajo-desktop" "$out/x11" > "$out/x11.raw"
KPT_INPUT_ONLY=1 dbus-run-session -- xvfb-run -a "$out/xframe" "$PWD/.build/kajo-desktop" "$out/input"
# Repeat with KPT_TEST_CAGE=/absolute/path/to/cage for nested Wayland. Use a private
# XDG_RUNTIME_DIR (0700); fixture selects wlroots X11/pixman and GDK_BACKEND=wayland.
rustc --edition 2024 "$lab/quantiles.rs" -o "$out/quantiles"
"$out/quantiles" x11 "$out/x11.raw"
# Ghostty tabs against VTE tabs, in the app that `make ghostty-desktop` builds:
KPT_TABS_ONLY=1 dbus-run-session -- xvfb-run -a -s "-screen 0 1280x1024x24" \
  "$out/xframe" "$PWD/.build/ghostty-linux/kajo-desktop" "$out/tabs" > "$out/tabs.raw"
"$out/quantiles" tabs "$out/tabs.raw"
```

For A, build `native-host` from the [included host sources and instructions](../../research/native-execution/lab/host/README.md). The viewer’s two reference modules are byte-for-byte copies of the included research engine and host protocol and are explicit gate inputs. Build `rustc --edition 2024 -O "$lab/snapshot-frame.rs" -L "$KAJO_VT_LIB_DIR" -C "link-arg=-Wl,-rpath,$KAJO_VT_LIB_DIR" -o "$out/a-view"`. Repeat the xframe invocation with `KPT_SNAPSHOT_ONLY=1 KPT_RESEARCH_HOST=/absolute/native-host KPT_RESEARCH_VIEW="$out/a-view"` and a new output directory. This binary is **not** a production attachment option. Earlier exploratory comparator trials are retained separately, not pooled. Select the expected run profile (x11, wayland, snapshot-x11, snapshot-wayland or resources); even a wholly missing series must be reported. The quantile tool exits **4** on an incomplete series.

## Before a product release

1. **Prove interaction fidelity.** Hardware macOS/Wayland keystroke-to-frame, fonts and fallback, bidi/emoji/ligatures, IME candidate positioning, HiDPI, selection/clipboard under mouse capture, screen reader navigation, richer key protocols, and accessibility of history. Graphics intentionally disabled: design a bounded inline image capability without enabling host/client file access. Native widgets do not make these claims true automatically.
2. **Prove failure and performance limits.** Independent machine shutdown/sleep and reattach from another authorized device deferred; OS logout policies, physical GPU/power, sustained high-latency SSH, disk-full creation, full concurrent-client and multi-session stress, long-idle retention and slow observer memory need further qualification. Raw shell environment is deliberately not copied wholesale. No files or artifacts move with a handle.
3. **Harden the owner/package.** Replace hand-maintained FFI with a qualified binding pipeline or an explicitly reviewed ABI change process. Qualify deterministic release builds and library loading/security on both OSes. Add operational policy for abandoned owners, bounded catalogue cleanup and disk budgets; never silently stop live terminals to make space.
4. **Improve discovery and the view.** Native menu to create/find/reattach and show unknown vs stopped; retain direct local shell as default. Evaluate a dedicated native grid surface if this widget adapter cannot meet measured accessibility or latency targets. Persist only user-selected workspace references, not control tokens or automatic restart instructions.
