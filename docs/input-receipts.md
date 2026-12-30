# Input receipts: what happened to my input?

**Kajo 0.3.0 / Salomoniko step 2 · decided 11 December 2026 and built; evidence and limits in [validation](persistent-v0/validation.md#input-receipts).** This page proposes the wire and client rules for step 2 of [Salomoniko](salomoniko.md#implementation-order-and-proof): "Make input truth observable." It applies the [operation contract](execution-backbone.md#operation-contract) for **Send terminal input** to the experimental [KPT1 owner and relay](persistent-v0/contract.md). Yair decided the four questions at the end on 11 December 2026.

## Today

- The owner writes an `INPUT` request to the PTY with a patience of 250 ms without progress, two seconds in all (`io::write_counted`) and answers with a text ACK: "accepted by PTY; app delivery unconfirmed".
- The relay drops that ACK. A client hears about input only when it fails, as an `ERR` at sequence 0.
- Refused-before-writing ("current controller lease required", "owner busy; nothing was done; retry") and partly written ("the program is not reading: 3 of 8 bytes reached the terminal; do not retry") arrive the same way, so a client cannot tell them apart.
- Nothing names a request, so a client cannot match an answer to what it sent.

## The promise

For each submission, a client shows exactly one of these, and changes it only on evidence:

| State | Evidence | What the person may do |
|---|---|---|
| Draft | Never left the composer | Edit, send |
| Sending | Request written to the relay, no receipt yet | Wait; nothing else is sent meanwhile |
| Written | Receipt: all *n* bytes entered the terminal driver | Watch the screen |
| Partly written | Receipt: *k* of *n* bytes entered, then it stopped | Inspect the live command line; never resend the rest |
| Refused | Receipt: nothing was written, with the reason | Edit; sending again is a new request |
| Busy | Receipt: another submission to this terminal is still outstanding; nothing was written | Wait for the first one's receipt |
| Duplicate | Receipt: this request id was already used and its outcome is no longer known; nothing was written | Look at the screen; never resend |
| May have been sent | No receipt before the connection ended | Reconnect and look; never resent automatically |

"Written" means the PTY driver accepted the bytes. It does not mean a program read them, acted on them, or finished.

## Wire

### Typed session decisions (#95, experimental)

The owner, relay and client use the following additive KPT1 conventions.
An owner command refusal at sequence zero can prefix its UTF-8 reason with
two bytes: 0x1f and 0x01 for control held elsewhere or 0x02 for a lost
lease. The relay preserves these tags. They are control characters removed
by existing display sanitizers. Untagged refusals are generic; never infer a
lease transition from prose. A transient renewal failure does not itself
revoke control. A confirmed lost lease returns the attachment to observing.
For an owner without tags the relay bounds the lease by five seconds from
the last grant or possible renewal. A rejected or unsent renewal after that point
returns to observing too. An unanswered renewal might have succeeded;
an explicit refusal or a request that never left cannot extend that bound.

The relay acknowledges its return to observing **before** reporting lease
loss. That notice concerns the old grant, never a later control request.
If a relay forwards the owner's tagged loss while still reporting control,
the client replaces the attachment instead of reusing a possibly stale token.

The binding adds `reason: control-busy | lease-lost | previous-control` to refusal
events and `retry: backoff | stop` to open errors. A local locked-key
failure before opening waits for foreground. Configuration, pin and authentication failures
never retry automatically. A background transition cancels a queued intent
and releases control; a reconnect opens a new observer, not a pending send.
Only the current attachment can change a session. END fixes the final screen
but is not a receipt. A link lost with an outstanding send leaves its outcome
uncertain, separate from the editable draft.

CLI send JSON now includes the same `repeat` flag as binding receipts.
It qualifies the entire historical outcome, including byte counts. A repeat
is never a new write, even if the earlier outcome was written. It cannot
clear a new draft. A repeat with state `duplicate` means the earlier outcome
is no longer available. No changes to the receipt format or ledger.

A client that distinguishes historical outcomes sends `repeat-total-v1`
as the payload of its FEATURES question. The relay still answers
`receipt-v1`. Without that opt-in, a repeat gets a duplicate reply matching
the current request length: the peer may discard a different length or
mistake an equal length for fresh success. The owner never writes again.

On a relay that answered FEATURES, the binding prefixes reacquisition after
a grant with another FEATURES question. The requests travel together.
Its ordered reply separates generic errors about the previous grant
(`previous-control`) from refusals of the new request. Those earlier errors
cannot cancel a new send or consume a background cancellation.
Release stops local use and renewal immediately. A grant already in flight
still settles a cancellation. Even if an older relay drops its token without
acknowledging observer status, the next request needs its own answer.

END finalizes the screen immediately. An outstanding receipt can follow
on the same link. The interactive client keeps reading it until the reply
or actual disconnection, without delaying painting or detach. Losing
that answer leaves input uncertain, not the terminal's final screen.

Clients that negotiate receipts send `FEATURES` before any other command,
including resize. Only an untagged command refusal while that probe is
outstanding can indicate a legacy relay.

Three additions. `kajo.cells/1` and the meaning of `INPUT` and its ACK stay as they are, so the desktop presenter's live typing and old clients are unchanged.

- **`FEATURES` (op 23)**, client → relay and relay → owner, first sent after attaching. The owner answers with its capabilities, `receipt-v1`; the relay replies with a `FEATURES` frame listing those it can carry. An old relay answers "operation denied for attachment" and an old owner "unsupported operation", both before any effect, and the relay then replies with an empty list. Either way the client knows Send is unavailable: a draft can be composed but not submitted.
- **`SUBMIT` (op 24)**, client → relay → owner. Data: a request id (u64, chosen by the client, random), then the text (at most 8,184 bytes): UTF-8, whose only control characters are newline, carriage return and tab. Anything else (Ctrl-C, escape sequences, a bracketed-paste end marker, DEL, C1) would act as keys, so the owner refuses it and the client does not send it. A submission is typed, not pasted: tab and return reach a line editor as the Tab and Enter keys. The owner answers every `SUBMIT` whose id it could read with exactly one receipt. A request it never took (its call queue full, the terminal stopped) gets an error instead, which the relay turns into "refused"; nothing was written.
- **`RECEIPT` (frame kind 25)**, owner → relay → client. Its sequence is the owner's after the write, so the client knows which screen cut the input preceded. Payload: request id u64; outcome u8; flags u8 (bit 0: a repeat of an earlier receipt); bytes written u32; bytes submitted u32; reason text, which the client shows only after `clean`.

| Outcome | Code | Who says so, and when |
|---|---|---|
| Refused | 0 | Owner: stale incarnation, no current lease, terminal ended, empty text, not text (see `SUBMIT`), the caller gone before the owner reached it (its socket, asked at that moment), or not one byte accepted. Relay: read-only attachment, owner unreachable before the request was sent, owner queue full. Nothing was written. |
| Written | 1 | Owner: all *n* bytes entered the terminal driver. |
| Partly written | 2 | Owner: *k* of *n* bytes entered, then the program stopped reading or the write failed. |
| Busy | 3 | Relay: this attachment already has a submission outstanding. Nothing was written; nothing is queued. |
| Duplicate | 4 | Owner: the id was used before and its receipt is no longer kept. Nothing was written. |
| Unknown | 5 | Relay: the request reached the owner's socket but its answer was lost. The client shows "may have been sent". |

**Repeats (decision 2).** Per incarnation the owner tracks up to 1,048,576 distinct
submission IDs (including refused submissions; eight bytes per ID plus hash table
overhead) and the last 64 receipts. A stale incarnation is refused first. A repeat
gets the original receipt even without a lease, flagged as a repeat, or **duplicate**
once that receipt is evicted. Neither writes anything.

The owner reserves space before attempting a write. At capacity, or if reservation
fails, new IDs get **refused** with zero bytes and “submission ledger full” for the
rest of this incarnation. Those refusals are not cached; retrying cannot write.
Previously tracked IDs still resolve as above. Observation, ordinary terminal
input, inspection and stop remain available. Start a new execution for new
submissions; never retry uncertain input automatically.

**One in flight (decision 3).** Only the current lease holder can submit, the owner serves calls one at a time, and the relay holds at most one submission per attachment: a second is answered **busy** at once, not queued. Together that is one outstanding submission per terminal session; other terminals are unaffected. The relay makes the owner call on its own thread, so lease renewals keep flowing meanwhile; typing (`INPUT`, `KEY`, `MOUSE`) is refused until the receipt, so Enter cannot overtake the submission and run the line before it. Resizing is not refused.

The owner reports the total it has written for submissions as `submitted=` in `inspect`: the host-side count the proofs compare with what clients say.

## Client rules

1. **One submission in flight.** The next is submitted only after a receipt or the connection's end.
2. **No receipt before the connection ends: "may have been sent".** Keep that text apart from any new draft. Never resend it, even to the same handle after reconnecting, and attach as an observer again.
3. **A receipt for an id the client is not waiting for is ignored,** as are frames from a retired attachment.
4. **A peer without `receipt-v1` may still be observed.** It never offers confirmed Send.

## Out of scope for v1

- Receipts from the program (did the agent read it?). They need an explicitly advertised program target ([backbone](execution-backbone.md#two-races-the-design-must-settle)).
- Receipts for keys, mouse, resize and interrupt: the desktop keeps live `INPUT`/`KEY`.
- Exactly-once delivery across a lost reply, and any durable input queue.

## Proof before any phone interface

**Unit tests:**
- The owner's outcome mapping, including a partial write to a reader that stops.
- Duplicate ids.
- The receipt codec.
- The client state machine, with every frame order and a loss at each point.

**On a real owner (lifecycle):**
1. Written: a receipt of *n*, and the host's `submitted=` count grows by *n*.
2. The program is not reading: partly written, *k* of *n*.
3. No lease, an expired lease, a stale incarnation: refused, and the host's count is unchanged. A repeated id: the original receipt, flagged, and the count unchanged.
4. Cut the route before admission, and again after the write but before the receipt. Both clients say "may have been sent"; the host counts differ (0 and *n*). Reconnecting sends zero extra copies.
5. Under an output flood and bulk history paging, the receipt still arrives within a bound.
6. An old relay or owner: `FEATURES` refused, Send unavailable, observation unaffected.

## Decisions (Yair, 11 December 2026)

1. **New operations alongside `INPUT`: approved.** `INPUT` keeps its meaning. A submission has its own lifecycle, acknowledgement and failure semantics, so it gets its own operation.
2. **The owner refuses repeated request ids: approved.** The owner prevents duplicate submissions. A repeated id never causes a second submission; it gets the previous outcome if that is still known, and otherwise an explicit duplicate answer. A lost acknowledgement never triggers an implicit resubmission.
3. **One submission in flight: approved.** One outstanding submission per terminal session. Further submissions get an explicit busy answer; no implicit queueing in v1. Independent terminal sessions keep working concurrently.
4. **Text only in v1: approved.** Keys, mouse, resize and interrupt keep today's path. Enforced (Yair, 12 December 2026): a submission is UTF-8 text whose only control characters are newline, carriage return and tab.
