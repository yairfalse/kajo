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
// may be one socket). Both must be blocking descriptors.
//
// Ownership: if R or W is not a number naming an open descriptor, the answer is an
// error and both stay the caller's. Otherwise both are handed over whatever the answer:
// on an error they are already closed; on success the session closes them.
//
// Or, in a build with the ssh feature, {"handle": "...", "ssh": {"address": "host:port",
// "user", "key_file", "host_key", "command"}}: the library reaches the host itself
// over SSH, in this process. It accepts only `host_key` (pinned, ed25519, as in a .pub
// file), authenticates only with the unencrypted ed25519 key in `key_file`, forwards
// nothing, and has the host's login shell run `command`: the relay, such as
// "kajo-host rpc"; quote anything you build into it. This call then blocks for up to
// about 11 s: keep it off the main thread. A cut connection is the end of the session,
// as with descriptors. A request with both descriptors and an ssh route is refused (its
// descriptors closed, as above).
//
// Ignores SIGPIPE for the process, so a vanished relay is an error, not a crash.
// Answers {"session": N} or {"error": "..."}.
char *kajo_client_open(const char *request);

// {"act": "control"} | {"act": "release"} | {"act": "submit", "id": N, "text": "..."}.
// Answers {"ok": true} or {"error": "..."}; the outcome arrives later as an event.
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
//   {"event": "screen", "status": "live" | "ended" | "last-seen" | ..., "sequence", "text", "widths", ...}
//   {"event": "receipt", "state": "written" | "partly-written" | "refused" | "busy" |
//    "duplicate" | "may-have-been-sent", "written", "of", "sequence", "repeat", "why"}
//   {"event": "refused", "why"}: the host refused a request, such as taking control
//   {"event": "disconnected", "why"}: nothing more will arrive; still call close
// The screen event is always the latest screen: intermediate ones are not queued, and
// its order relative to other events is not promised. An app that leaves 256 other
// events unread loses the session (disconnected) rather than losing events; a receipt
// is never dropped, and an outstanding submission is then "may-have-been-sent".
char *kajo_client_next(uint64_t session, uint32_t timeout_ms);

// Ends the session and forgets its number. Never waits on the relay: closing the
// request side ends the relay, which releases control. Closing twice does nothing.
void kajo_client_close(uint64_t session);

void kajo_client_free(char *answer);

#ifdef __cplusplus
}
#endif

#endif
