# Input receipts: what happened to my input?

**Kajo 0.3.0 / Salomoniko step 2 · design proposal, not implemented.** This page proposes the wire and client rules for step 2 of [Salomoniko](salomoniko.md#implementation-order-and-proof): "Make input truth observable." It applies the [operation contract](execution-backbone.md#operation-contract) for **Send terminal input** to the experimental [KPT1 owner and relay](persistent-v0/contract.md). The four decisions at the end need a person's answer before any code.

## Today

- The owner writes an `INPUT` request to the PTY with a 250 ms patience (`io::write_within`) and answers with a text ACK: "accepted by PTY; app delivery unconfirmed".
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
| May have been sent | No receipt before the connection ended | Reconnect and look; never resent automatically |

"Written" means the PTY driver accepted the bytes. It does not mean a program read them, acted on them, or finished.

## Wire

Three additions. `kajo.cells/1` and the meaning of `INPUT` and its ACK stay as they are, so the desktop presenter's live typing and old clients are unchanged.

- **`FEATURES` (op 23)**, client → relay and relay → owner, sent once after attaching. The reply lists capabilities, e.g. `receipt-v1`. An old relay answers "operation denied for attachment" and an old owner "unsupported operation", both before any effect. The client then knows Send is unavailable: a draft can be composed but not submitted.
- **`SUBMIT` (op 24)**, client → relay → owner. Data: a request id (u64, chosen by the client, unique per attachment), then the bytes (at most 8 KiB with the id). The owner admits it like `INPUT`: current incarnation, current lease, not busy, not empty. It also refuses an id it has already seen from this lease (decision 2). Then it calls `write_within`.
- **`RECEIPT` (frame kind 25)**, owner → relay → client, forwarded unchanged. Exactly one per `SUBMIT` the owner received. Its sequence is the owner's after the write, so the client knows which screen cut the input preceded. Payload: request id u64, outcome u8 (0 refused, 1 written, 2 partly written), bytes written u32, bytes submitted u32, reason text. The client shows the text only after `clean`.

The owner's outcome follows `write_within` exactly:
- Every admission refusal gives **refused** with 0 bytes.
- A write that stops after *k* bytes gives **partly written** with *k* of *n*.
- A complete write gives **written** with *n*.

A reply lost on the way never becomes a receipt.

## Client rules

1. **One submission in flight per attachment.** The next waits for a receipt or for the connection's end.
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
1. Written: a receipt of *n*, and the host's byte count grows by *n*.
2. The program is not reading: partly written, *k* of *n*.
3. No lease, an expired lease, a stale handle, a busy owner: refused, and the host's byte count is unchanged.
4. Cut the route before admission, and again after the write but before the receipt. Both clients say "may have been sent"; the host counts differ (0 and *n*). Reconnecting sends zero extra copies.
5. Under an output flood and bulk history paging, the receipt still arrives within a bound.
6. An old relay or owner: `FEATURES` refused, Send unavailable, observation unaffected.

## Decisions for review

1. **New `SUBMIT`/`RECEIPT` alongside `INPUT`**, rather than changing what `INPUT` and its ACK mean. Proposed: new. Legacy ACKs and errors cannot be reinterpreted safely (backbone, "Where today's implementation stops").
2. **The owner refuses a repeated request id.** It keeps the last 64 ids per lease. Proposed: yes. The client never resends, but this makes a relay bug or replay harmless at the one place that writes.
3. **One submission in flight per attachment.** Proposed: yes. It keeps the order and the bound simple; pipelining can come later if a measurement asks for it.
4. **Text submissions only in v1.** Proposed: yes. Keys and live typing keep today's path.
