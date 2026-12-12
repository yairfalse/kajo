// The narrow binding to Kajo's client core (docs/platform-boundary.md). Not a frozen
// ABI: it changes until a second app uses it.
//
// Every function that returns char * returns one JSON object, owned by the caller, who
// frees it with kajo_client_free. The app never receives a file descriptor, a pointer
// into the library's state or a callback.
#include <stdint.h>

// {"handle": "...", "read_fd": R, "write_fd": W}: attach, observing, to the terminal
// `handle` through a relay that writes frames to R and reads requests from W. The
// descriptors become the session's; it closes them. Ignores SIGPIPE for the process,
// so a vanished relay is an error, not a crash.
// Answers {"session": N} or {"error": "..."}.
char *kajo_client_open(const char *request);

// {"act": "control"} | {"act": "release"} | {"act": "submit", "id": N, "text": "..."}.
// The outcome arrives later as an event. Answers {"ok": true} or {"error": "..."}.
char *kajo_client_act(uint64_t session, const char *intent);

// Waits up to timeout_ms for the next event and answers it, or {"event": "none"}:
//   {"event": "role", "role": "controller" | "observer"}
//   {"event": "screen", "status": "live" | "ended" | "last-seen" | ..., "sequence", "text", "widths", ...}
//   {"event": "receipt", "state": "written" | "partly-written" | "refused" | "busy" |
//    "duplicate" | "may-have-been-sent", "written", "of", "sequence", "why"}
//   {"event": "refused", "why"}: the host refused a request, such as taking control
//   {"event": "disconnected", "why"}: nothing more will arrive
// The screen event is always the latest screen: intermediate ones are not queued.
char *kajo_client_next(uint64_t session, uint32_t timeout_ms);

// Ends the session: closes the request side, which ends the relay and releases control.
void kajo_client_close(uint64_t session);

void kajo_client_free(char *answer);
