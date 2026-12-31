// The narrow binding to Kajo's client core (docs/platform-boundary.md). Not a frozen
// ABI: it changes until a second app uses it.
//
// Every function that returns char * returns one JSON object, owned by the caller, who
// frees it with kajo_client_free. The app never receives a file descriptor, a pointer
// into the library's state or a callback. Any function may be called from any thread.
#ifndef KAJO_CLIENT_H
#define KAJO_CLIENT_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// {"handle": "...", "read_fd": R, "write_fd": W}: attach, observing, to the terminal
// `handle` through a relay that writes frames to R and reads requests from W (R and W
// may be one socket). Hand over exclusive blocking descriptors. The binding
// enables nonblocking I/O internally; no other user may share their flags.
//
// Ownership: if R or W is not a number naming an open descriptor, the answer is an
// error and both stay the caller's. Otherwise both are handed over whatever the answer:
// on an error they are already closed; on success the session closes them.
//
// Or, in a build with the ssh feature, {"handle": "...", "ssh": {"address": "host:port",
// "user", "key_file", "host_key", "command"}}: the library reaches the host itself
// over SSH, in this process. It accepts only `host_key` (pinned, ed25519, as in a .pub
// file), authenticates only with the unencrypted ed25519 key in `key_file`, or with the
// key of `key_seed` in its place (see kajo_client_ssh), forwards
// nothing, and has the host's login shell run `command`: the relay, such as
// "kajo-host rpc"; quote anything you build into it. This call then blocks for up to
// about 11 s: keep it off the main thread. A cut connection is the end of the session,
// as with descriptors. A request with both descriptors and an ssh route is refused (its
// descriptors closed, as above).
//
// Ignores SIGPIPE for the process, so a vanished relay is an error, not a crash.
// Answers {"session": N} or {"error": "...", "retry": "backoff" | "stop"}.
char *kajo_client_open(const char *request);
// In a build with the ssh feature, what an app asks before it has a route:
//   {"ask": "address", "typed": "..."} answers {"address": "host:port" | "[v6]:port"}:
//   the canonical machine identity for what a person typed, with port 22 unless one is
//   given. IP addresses are canonical, DNS names are lowercase and lose one final root
//   dot. An IPv6 address with a port needs brackets. This question is a pure local parse
//   and does not perform network I/O.
//   {"ask": "public-key", "key_seed": "<64 hex digits>"} answers {"public_key":
//   "ssh-ed25519 AAAA…"}: the line a host puts in authorized_keys. The seed is 32 random
//   bytes from the platform's secure generator, kept in the platform's key store; the
//   library keeps nothing.
//   {"ask": "host-key", "address": "host:port" | "[v6]:port"} answers {"host_key":
//   "ssh-ed25519 AAAA…", "fingerprint": "SHA256:…"}: the key that address offers,
//   with nothing authenticated or sent. It is only what that address said: show the
//   fingerprint to the person before pinning host_key. Blocks for up to about 10 s.
//   {"ask": "terminals", "ssh": {...}} with the route of kajo_client_open and no
//   handle answers {"list": {"host", "terminals": [{...}], "partial", "warnings"}}:
//   the host's own list, as `kajo-host work` prints it. Its "work" is everything open
//   there, in any terminal: {"intent", "program", "directory", "since", "pid", "session",
//   "terminal"}, the last a handle where it can be opened and null where only its own
//   window shows it. "work" is absent where the host's Kajo is too old to say, and null
//   where it could not; neither means that nothing is open. Text in it comes from the
//   host: show it as text, never act on it. Blocks for up to about 17 s: 10 to
//   connect, 5 for the answer, 2 to hang up; twice that for a host with an older Kajo.
// Answers {"error": "..."} otherwise.
char *kajo_client_ssh(const char *request);

// {"act":"capabilities"} answers synchronously with {ok, known, history, search}
// (booleans). Wait for known before treating an absent capability as definitive.
// {"act":"history"} or {"act":"search","text":"..."} asks for the newest
// retained rows. Optional "limit": 1..32. For earlier rows pass the previous
// "sequence" and its positive "start" as "before". One page pending or unread.
// Search is literal, case-sensitive, 1..512 UTF-8 bytes, no control characters.
// Neither operation needs control. An unsupported request returns an error.
//
// {"act":"earlier","from":N,"anew":B} reads the rows above the running screen for an app
// that shows them in place: from N on, counted from the oldest, of the screen's "above". Each
// call asks for one page of at most 32 rows and answers {"ok":true} also where all of it is
// known or a page is on its way, so call it again after each "earlier" and each screen
// while rows of interest are missing. "anew" is for an app that holds no rows: keep them
// only while a person reads, since later they can be others, even if as many are there. It
// needs no control.
//
// {"act": "control"} | {"act": "take-over"} | {"act": "release"}
// | {"act": "submit", "id": N, "text": "..."}
// | {"act": "key", "key": "interrupt" | "tab" | "backtab" | "escape" | "backspace" | "up"
// | "down" | "left" | "right"}. "backtab" is Shift-Tab.
// | {"act": "scroll", "rows": N, "column": X, "row": Y}: turns the wheel for a program that
// scrolls by itself (the screen's "scrolls"), 1..60 rows, negative for what came earlier.
// The cell, counted from one, is where the finger is; without it, the middle. It is typing:
// it needs control and has no receipt. Any other program is an error: use history. The host
// makes it a wheel event or an arrow key, whichever the program wants when it arrives, and
// refuses it once the program is gone.
// | {"act": "resize", "cols": N, "rows": N}: the terminal takes this shape for everyone who
// watches it, so it needs control, like typing. The next screens have the new size.
// Answers {"ok": true} or {"error": "..."}; the outcome arrives later as an event.
// "control" is refused ("control-busy") while another device has it. "take-over" gets it
// from that device, which can then only watch, and nothing it still sends is typed. Send it
// only when a person asked for exactly that. A host too old for it refuses.
// A key needs control and has no receipt: ok means it was sent, and a host that did
// not take it answers with a "refused" event. No other key name is sent.
// Give each new submission a fresh random id. The same id again writes nothing: it
// returns the earlier outcome with "repeat": true while the host still keeps it (its
// last 64 receipts), and "duplicate" after that.
// A new submission is refused until the previous one's receipt has been read.
// A submission answered with an error was not sent. Once answered ok, its receipt event
// is its only outcome, "may-have-been-sent" included: never resend it on your own.
// A request the connection cannot take ends the session (disconnected).
char *kajo_client_act(uint64_t session, const char *intent);

// Waits up to timeout_ms for the next event and answers it, or {"event": "none"}:
//   {"event": "role", "role": "controller" | "observer"}
//   {"event":"history", "handle", "query" (null for browse),
//    "status":"ready" | "empty" | "expired" | "unavailable"}
// Ready/empty include "sequence", zero-based "start", "total" retained,
// "lines", parallel "wraps" (true continues on the next row), "partial"
// (this page alone does not cover all retained rows), "matches" (starting
// row numbers in this page, null for browse). Page-local hits are not a
// complete search of other pages. Page backward without skipping rows to
// include hits spanning soft wraps. A match can continue onto the same-cut
// live grid; the returned lines never include it. Never join handles, sessions
// or cuts. Restart from newest after expiry. Disconnect ends pending reads.
//   {"event":"earlier", "status":"ready" | "expired" | "unavailable"}
// Ready has "start", "lines" and "wraps" as above, each row once, "sequence",
// "fresh": forget all rows told before, they have moved, and "newest": the rows fit to the
// screen with this sequence, with none missing between. Expired: the terminal printed
// meanwhile, ask again.
//   {"event": "screen", "status": "live" | "ended" | "last-seen" | ..., "sequence", "text", "widths",
//    "lines", "cursor", "cursor_visible", "scrolls", ...}
//   {"event": "receipt", "state": "written" | "partly-written" | "refused" | "busy" |
//    "duplicate" | "may-have-been-sent", "written", "of", "sequence", "repeat", "why"}
//   {"event": "refused", "why", "reason"?: "control-busy" | "lease-lost" | "previous-control"}
// A lease-lost or previous-control notice cannot answer a new request for control.
//   {"event": "disconnected", "why", "retry": "backoff" | "stop", "reason"?}: still call
//     close. "reason" is "terminal-gone" where the machine has no such terminal any more
// A repeat is an earlier outcome, never a new write. Never parse "why" for policy.
// "text" is each row as plain text, for checks and accessibility; "lines" is each row as
// runs for painting: {"x", "text", "span"?, "flags"?, "fg"?, "bg"?}. Without "span", a
// run is one cell per Unicode scalar of its text from column x; with it, the text is one
// grapheme to place as a unit over span cells. "flags": bit 0 bold, 1 italic, 2 faint,
// 3 blink, 4 inverse, 5 invisible, 6 strikethrough, 7 overline; bits 8-10 the underline
// (1 single, 2 double, 3 curly, 4 dotted, 5 dashed). Bit 15 at x=0 means the row
// soft-wraps to the next row, not a paint style. "fg" and "bg" are "#rrggbb"
// overrides; absent means the app's own colours. Cells that show nothing have no run.
// "above": how many earlier rows the host keeps above the screen, none where it "scrolls".
// "scrolls": the program scrolls by itself and the host keeps no rows of it, so what came
// earlier is asked for with {"act": "scroll"}, not with {"act": "history"}.
// The screen event is always the latest screen: intermediate ones are not queued, and
// its order relative to other events is not promised. An app that leaves 256 other
// events unread loses the session (disconnected) rather than losing events; a receipt
// is never dropped, and an outstanding submission is then "may-have-been-sent".
char *kajo_client_next(uint64_t session, uint32_t timeout_ms);

// Reads the same queue, consuming one event just like kajo_client_next.
// Only screen events differ: "runs" replaces "lines". Each row is a flat
// array starting with its stride. [2, x, text, ...] is plain narrow text;
// [6, x, text, span, flags, fg, bg, ...] carries styles or unit graphemes.
// A span of zero means one cell per Unicode scalar, 1 or 2 a single unit.
// Colours are 0xRRGGBB integers, or -1 for the default. Empty row: [2].
// The whole grid, including "text" and "widths", is present on every screen.
char *kajo_client_next_compact(uint64_t session, uint32_t timeout_ms);

// Same queue and ownership. For one serial viewer, pass 0 initially or to
// request a full cut on the next screen. Otherwise pass the last accepted
// screen's "frame" (opaque, local to this session, not the host sequence).
// Every screen has a new frame and complete metadata. If "changed" is absent,
// replace all rows as in next_compact. Otherwise it lists increasing zero-based
// row numbers: text, widths and runs contain ONLY these rows, in that order.
// An empty list updates metadata alone. A stale base gets a full cut.
char *kajo_client_next_changes(uint64_t session, uint32_t timeout_ms, uint64_t base);

// For when the app doubts the connection: it was away, or the network changed. Asks the
// host for a sign of life and returns at once. If none comes within three seconds, and
// nothing else does, the session ends as after any lost connection; otherwise nothing
// changes. Only for an "ssh" route; does nothing for another one or an unknown session.
void kajo_client_check(uint64_t session);

// Cancel transport without forgetting unread events. Drain with next, then
// close to free the session. Cannot withdraw input already written.
void kajo_client_cancel(uint64_t session);

// Ends the session and forgets its number. Never waits on the relay: closing the
// request side ends the relay, which releases control. Closing twice does nothing.
void kajo_client_close(uint64_t session);

void kajo_client_free(char *answer);

#ifdef __cplusplus
}
#endif

#endif
