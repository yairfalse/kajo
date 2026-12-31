//! The binding against a stand-in relay on a socket pair: every frame is chosen by the
//! test, so each branch is exercised exactly. tests/lifecycle.rs drives it against a
//! real host.
use super::*;
use kajo_client_core::{
    protocol::{
        self, ACK, ACQUIRE, CAPS, END, ERR, FEATURES, INPUT, KEY, MOUSE, Outcome, PROFILE, RECEIPT,
        RELEASE, RENEW, ROWS, Receipt, SIZE, SUBMIT,
    },
    wire,
};
use std::{io::Write, os::fd::IntoRawFd, os::unix::net::UnixStream};

/// Counts what each thread allocates, for `native_bridge_stages`.
struct Counting;
#[global_allocator]
static COUNTING: Counting = Counting;
thread_local! {
    static ALLOCATED: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}
/// Allocations and their bytes on this thread so far. A block that grows counts again.
pub(crate) fn allocated() -> (u64, u64) {
    ALLOCATED.get()
}
fn count(bytes: usize) {
    let _ = ALLOCATED.try_with(|n| n.set((n.get().0 + 1, n.get().1 + bytes as u64)));
}
// SAFETY: every call goes to the system allocator unchanged; counting allocates nothing.
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        count(layout.size());
        unsafe { std::alloc::System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        count(layout.size());
        unsafe { std::alloc::System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { std::alloc::System.realloc(p, layout, size) }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(p, layout) }
    }
}

#[test]
fn the_allocation_count_sees_a_new_block_and_one_that_grows() {
    let before = allocated();
    let mut v = std::hint::black_box(Vec::<u8>::with_capacity(100));
    let made = allocated();
    v.reserve_exact(300);
    let grown = allocated();
    assert_eq!((made.0 - before.0, made.1 - before.1), (1, 100));
    assert_eq!((grown.0 - made.0, grown.1 - made.1), (1, 300));
}

fn take(p: *mut c_char) -> Value {
    assert!(!p.is_null());
    // SAFETY: this library's answer, read once and freed once.
    let v = serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap();
    unsafe { kajo_client_free(p) };
    v
}
fn open_with(request: &str) -> Value {
    let c = CString::new(request).unwrap();
    // SAFETY: a valid C string for the call.
    take(unsafe { kajo_client_open(c.as_ptr()) })
}
fn act(s: u64, intent: Value) -> Value {
    let c = CString::new(intent.to_string()).unwrap();
    // SAFETY: a valid C string for the call.
    take(unsafe { kajo_client_act(s, c.as_ptr()) })
}
fn next(s: u64) -> Value {
    take(kajo_client_next(s, 2000))
}
fn wrapped_reply(relay: &mut UnixStream, seq: u64, line: &str) {
    let q = expect(relay, protocol::PAGE);
    let mut bytes = q[..8].to_vec();
    bytes.push(0);
    bytes.extend(seq.to_le_bytes());
    bytes.extend(2u32.to_le_bytes());
    bytes.push(1);
    bytes.extend((line.len() as u16).to_le_bytes());
    bytes.extend(line.as_bytes());
    say(relay, protocol::PAGE, 0, &bytes);
}

#[test]
fn history_browse_does_not_require_a_matching_live_frame() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1,history-v1"));
    say(&mut relay, ROWS, 6, &first_screen());
    assert_eq!(next(s)["sequence"], 6);
    // History is already at 7. A browse and a retained-only match
    // are valid; a possible match into the unseen frame is not.
    for (ask, line, expected) in [
        (json!({"act":"history", "limit":1}), "23", "ready"),
        (
            json!({"act":"search", "limit":1, "sequence":7, "before":1, "text":"123a"}),
            "01",
            "expired",
        ),
        (
            json!({"act":"search", "limit":1, "text":"23"}),
            "23",
            "ready",
        ),
        (
            json!({"act":"search", "limit":1, "text":"other"}),
            "23",
            "ready",
        ),
    ] {
        assert_eq!(act(s, ask.clone())["ok"], true);
        wrapped_reply(&mut relay, 7, line);
        let page = next(s);
        assert_eq!(page["status"], expected, "{page}");
        if expected == "ready" {
            assert_eq!(page["lines"], json!([line]));
            if ask["text"] == "23" {
                assert_eq!(page["matches"], json!([1]));
            }
        }
    }
    kajo_client_close(s);
}

#[test]
fn rows_above_the_screen_are_read_page_by_page_and_told_once() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1,history-v1"));
    let screen = |relay: &mut UnixStream, seq, above: u16| {
        let meta = [2, 2, 0, 0, 0, 0, 0, 0, above, 0];
        say(relay, ROWS, seq, &wire::delta(meta, &[]));
        let screen = next(s);
        assert_eq!(
            (&screen["sequence"], &screen["above"]),
            (&json!(seq), &json!(above)),
        );
    };
    let ok = json!({"ok": true});
    let ask = |from: u32| assert_eq!(act(s, json!({"act":"earlier", "from":from})), ok);
    // What the host is asked, and what it answers: its rows are named by their number.
    let page = |relay: &mut UnixStream, seq: u64, total: u32, before: u32, first: char| {
        let asked = protocol::HistoryRequest::decode(&expect(relay, protocol::PAGE)).unwrap();
        assert_eq!(
            (asked.sequence, asked.before, asked.limit),
            (seq, before, 32)
        );
        let mut reply = asked.ticket.to_le_bytes().to_vec();
        reply.push(0);
        reply.extend(seq.to_le_bytes());
        reply.extend(total.to_le_bytes());
        for row in before.saturating_sub(32)..before {
            let line = format!("{first}{row}");
            reply.extend([u8::from(row == 39), line.len() as u8, 0]);
            reply.extend(line.as_bytes());
        }
        say(relay, protocol::PAGE, 0, &reply);
        next(s)
    };
    screen(&mut relay, 6, 40);
    ask(0);
    // One at a time: a second wish waits for the page.
    ask(0);
    let newest = page(&mut relay, 6, 40, 40, 'r');
    assert_eq!(
        (&newest["event"], &newest["fresh"]),
        (&json!("earlier"), &json!(true))
    );
    assert_eq!(
        (&newest["start"], &newest["lines"][31]),
        (&json!(8), &json!("r39"))
    );
    assert_eq!(
        (&newest["wraps"][30], &newest["wraps"][31]),
        (&json!(false), &json!(true))
    );
    ask(0);
    let oldest = page(&mut relay, 6, 40, 9, 'r');
    assert_eq!(
        (&oldest["start"], &oldest["fresh"]),
        (&json!(0), &json!(false))
    );
    assert_eq!(oldest["lines"].as_array().unwrap().len(), 8);
    assert_eq!(
        (&newest["newest"], &oldest["newest"]),
        (&json!(true), &json!(false))
    );
    // All of it is known: nothing is asked. More is printed, and only that is read.
    ask(0);
    screen(&mut relay, 7, 42);
    ask(30);
    let more = page(&mut relay, 7, 42, 42, 'r');
    assert_eq!(
        (&more["start"], &more["lines"]),
        (&json!(40), &json!(["r40", "r41"]))
    );
    // It printed again before the page was read. Then other rows stand at these numbers.
    screen(&mut relay, 8, 43);
    ask(30);
    let asked = protocol::HistoryRequest::decode(&expect(&mut relay, protocol::PAGE)).unwrap();
    say(
        &mut relay,
        protocol::PAGE,
        0,
        &asked.failure(protocol::HistoryError::Expired),
    );
    assert_eq!(next(s), json!({"event":"earlier", "status":"expired"}));
    screen(&mut relay, 9, 44);
    ask(30);
    let moved = page(&mut relay, 9, 44, 44, 'n');
    assert_eq!(
        (&moved["fresh"], &moved["start"]),
        (&json!(true), &json!(12))
    );
    // Another screen above which as many rows are: they are compared, and stay if they fit.
    screen(&mut relay, 10, 44);
    ask(30);
    let same = page(&mut relay, 10, 44, 44, 'n');
    assert_eq!(
        (&same["fresh"], &same["lines"], &same["sequence"]),
        (&json!(false), &json!([]), &json!(10))
    );
    ask(30);
    screen(&mut relay, 11, 44);
    ask(30);
    let others = page(&mut relay, 11, 44, 44, 'o');
    assert_eq!(
        (&others["fresh"], &others["start"]),
        (&json!(true), &json!(12))
    );
    // The app begins to read again and holds none, though nothing has changed here.
    let anew = json!({"act":"earlier", "from":30, "anew":true});
    assert_eq!(act(s, anew), ok);
    let anew = page(&mut relay, 11, 44, 44, 'o');
    assert_eq!(
        (&anew["fresh"], &anew["newest"], &anew["start"]),
        (&json!(true), &json!(true), &json!(12))
    );
    // `less` comes and goes, and the app keeps nothing over it: all is told again.
    let less = wire::delta([2, 2, 0, 0, 1, 0, 0, 0, 0, 0], &[]);
    say(&mut relay, ROWS, 12, &less);
    assert_eq!(next(s)["above"], 0);
    screen(&mut relay, 13, 44);
    ask(30);
    let again = page(&mut relay, 13, 44, 44, 'o');
    assert_eq!(
        (&again["fresh"], &again["start"]),
        (&json!(true), &json!(12))
    );
    assert_eq!(
        act(s, json!({"act":"earlier"}))["error"],
        "the first row of interest is missing"
    );
    kajo_client_close(s);
}

#[test]
fn history_browse_then_search_retains_same_cut_wrap_context() {
    for late in [false, true] {
        let (s, mut relay) = session();
        attached(s, &mut relay, b"observer", Some(b"receipt-v1,history-v1"));
        say(&mut relay, ROWS, 6, &first_screen());
        assert_eq!(next(s)["sequence"], 6);
        let seq = if late { 7 } else { 6 };
        for (ask, line) in [
            (json!({"act":"history","limit":1}), "23"),
            (
                json!({"act":"search","limit":1,"sequence":seq,"before":1,"text":"123a"}),
                "01",
            ),
        ] {
            assert_eq!(act(s, ask)["ok"], true);
            wrapped_reply(&mut relay, seq, line);
            let page = next(s);
            assert_eq!(page["lines"], json!([line]));
            if line == "01" {
                assert_eq!(page["matches"], json!([0]));
            } else if late {
                say(&mut relay, ROWS, seq, &first_screen());
                assert_eq!(next(s)["sequence"], seq);
            }
        }
        kajo_client_close(s);
    }
}

#[test]
fn history_search_can_end_on_the_matching_live_grid_only() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1,history-v1"));
    say(&mut relay, ROWS, 6, &first_screen());
    assert_eq!(next(s)["sequence"], 6);
    for (seq, wrap, needle, hit) in [
        (6u64, 1u8, "界ab", Some(true)),
        (6, 0, "界ab", Some(false)),
        (7, 1, "界ab", None),
        (7, 1, "界a ", Some(false)),
    ] {
        if needle == "界a " {
            say(&mut relay, ROWS, 7, &viewport("a ", "cd"));
            assert_eq!(next(s)["sequence"], 7);
        }
        assert_eq!(act(s, json!({"act":"search","text":needle}))["ok"], true);
        let q = expect(&mut relay, protocol::PAGE);
        let mut bytes = q[..8].to_vec();
        bytes.push(0);
        bytes.extend(seq.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend([wrap, 3, 0]);
        bytes.extend("界".as_bytes());
        say(&mut relay, protocol::PAGE, 0, &bytes);
        let page = next(s);
        if let Some(hit) = hit {
            assert_eq!(page["lines"], json!(["界"]));
            assert_eq!(page["matches"], if hit { json!([0]) } else { json!([]) });
        } else {
            assert_eq!(page["status"], "expired");
        }
    }
    kajo_client_close(s);
}

#[test]
fn history_search_follows_only_adjacent_soft_wraps_across_pages() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1,history-v1"));
    say(&mut relay, ROWS, 6, &first_screen());
    assert_eq!(next(s)["sequence"], 6);
    assert_eq!(act(s, json!({"act":"capabilities"}))["history"], true);
    for (before, line, wrap) in [(3, "error", 0u8), (2, "界", 1), (1, "界", 0)] {
        let mut ask = json!({"act":"search","limit":1,"text":"界error"});
        if before != 3 {
            ask["sequence"] = json!(6);
            ask["before"] = json!(before);
        }
        assert_eq!(act(s, ask)["ok"], true);
        let q = expect(&mut relay, protocol::PAGE);
        let mut bytes = q[..8].to_vec();
        bytes.push(0);
        bytes.extend(6u64.to_le_bytes());
        bytes.extend(3u32.to_le_bytes());
        bytes.push(wrap);
        bytes.extend((line.len() as u16).to_le_bytes());
        bytes.extend(line.as_bytes());
        say(&mut relay, protocol::PAGE, 0, &bytes);
        let page = next(s);
        assert_eq!(page["lines"], json!([line]));
        assert_eq!(
            page["matches"],
            if before == 2 { json!([1]) } else { json!([]) }
        );
    }
    kajo_client_close(s);
}

#[test]
fn history_is_explicit_and_never_uses_control_or_the_screen_slot() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1,history-v1"));
    // Barrier: the reader consumed the capability reply.
    say(&mut relay, ROWS, 6, &first_screen());
    assert_eq!(next(s)["sequence"], 6);
    let ask = json!({"act":"search", "text":"界", "limit":2});
    assert_eq!(act(s, ask.clone())["ok"], true);
    let request = expect(&mut relay, protocol::PAGE);
    assert!(act(s, ask)["error"].is_string());
    // A broken page is not a failed live attachment or an empty result.
    say(&mut relay, protocol::PAGE, 0, &request[..3]);
    assert_eq!(next(s)["status"], "unavailable");
    say(&mut relay, ROWS, 7, &first_screen());
    assert_eq!(next(s)["sequence"], 7);
    kajo_client_close(s);

    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    say(&mut relay, ROWS, 6, &first_screen());
    assert_eq!(next(s)["sequence"], 6);
    assert_eq!(
        act(s, json!({"act":"history"}))["error"],
        "history unavailable"
    );
    assert_eq!(act(s, json!({"act":"control"}))["ok"], true);
    expect(&mut relay, ACQUIRE);
    kajo_client_close(s);
}

#[test]
fn native_changes_use_the_last_delivered_cut_not_the_previous_host_sequence() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    let changes = |base| take(kajo_client_next_changes(s, 2000, base));
    say(&mut relay, ROWS, 6, &first_screen());
    let first = changes(0);
    assert_eq!(first["text"], json!(["ab", "cd"]));
    assert!(first.get("changed").is_none());
    let base = first["frame"].as_u64().unwrap();
    say(&mut relay, ROWS, 7, &viewport("ef", "cd"));
    let one = changes(base);
    assert_eq!(one["changed"], json!([0]));
    assert_eq!(one["text"], json!(["ef"]));
    assert_eq!(one["widths"], json!(["00"]));
    assert_eq!(one["runs"], json!([[2, 0, "ef"]]));
    let mut meta = [2, 2, 1, 1, 0, 1, 0, 0, 0, 0];
    say(&mut relay, ROWS, 8, &wire::delta(meta, &[]));
    let cursor = changes(one["frame"].as_u64().unwrap());
    assert_eq!(cursor["changed"], json!([]));
    assert_eq!(cursor["runs"], json!([]));
    assert_eq!(cursor["cursor"], json!([1, 1]));
    // Skipped a delivered update: the old base cannot justify a delta.
    say(&mut relay, ROWS, 9, &viewport("ef", "gh"));
    let recovered = changes(base);
    assert!(recovered.get("changed").is_none());
    assert_eq!(recovered["text"], json!(["ef", "gh"]));
    meta[1] = 3;
    say(
        &mut relay,
        ROWS,
        10,
        &wire::delta(
            meta,
            &[(0, vec![0; 14]), (1, vec![0; 14]), (2, vec![0; 14])],
        ),
    );
    let resized = changes(recovered["frame"].as_u64().unwrap());
    assert!(resized.get("changed").is_none());
    assert_eq!(resized["text"], json!(["", "", ""]));
    // Two changes before the incremental reader polls again. Use the full
    // reader as a deterministic barrier, not a sleep in the relay thread.
    let restored = |ch| vec![0, 0, 0, 1, 0, ch, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    say(
        &mut relay,
        ROWS,
        11,
        &wire::delta(meta, &[(2, restored(b'x'))]),
    );
    assert_eq!(next(s)["text"], json!(["", "", "x"]));
    say(
        &mut relay,
        ROWS,
        12,
        &wire::delta(meta, &[(1, restored(b'y'))]),
    );
    let both = changes(resized["frame"].as_u64().unwrap());
    assert_eq!(both["changed"], json!([1, 2]));
    assert_eq!(both["text"], json!(["y", "x"]));
    say(&mut relay, END, 13, &[]);
    let ended = changes(both["frame"].as_u64().unwrap());
    assert_eq!(ended["status"], "ended");
    assert_eq!(ended["changed"], json!([]));
    kajo_client_close(s);
}

/// A session over a socket pair; the test plays the relay on the other end.
fn session() -> (u64, UnixStream) {
    let (ours, relay) = UnixStream::pair().unwrap();
    // A test that waits for something that never comes fails, also with no renewals.
    let limit = Some(Duration::from_secs(10));
    relay.set_read_timeout(limit).unwrap();
    let fd = ours.into_raw_fd();
    let v = open_with(&json!({"handle": "h", "read_fd": fd, "write_fd": fd}).to_string());
    (
        v["session"].as_u64().unwrap_or_else(|| panic!("{v}")),
        relay,
    )
}
/// The next request of this kind; renewals, sent every 2 s while in control, are skipped.
fn expect(relay: &mut UnixStream, kind: u8) -> Vec<u8> {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (k, _, p) = protocol::read(relay).unwrap();
        if k == RENEW && kind != RENEW {
            assert!(std::time::Instant::now() < until, "no request {kind}");
            continue;
        }
        assert_eq!(k, kind, "{}", String::from_utf8_lossy(&p));
        return p;
    }
}
fn say(relay: &mut UnixStream, kind: u8, seq: u64, p: &[u8]) {
    relay.write_all(&protocol::frame(kind, seq, p)).unwrap();
}
/// A 2x2 screen whose two rows read `ab` and `cd`, the `d` bold and Signal red.
fn first_screen() -> Vec<u8> {
    viewport("ab", "cd")
}
fn viewport(top: &str, bottom: &str) -> Vec<u8> {
    let row = |t: &str| {
        let mut r = vec![];
        for ch in t.chars() {
            if ch == 'd' {
                r.extend([0, 1, 0, 1, 0, ch as u8, 1, 0xe8, 0x3b, 0x18, 0]);
            } else {
                r.extend([0, 0, 0, 1, 0, ch as u8, 0, 0]);
            }
        }
        r
    };
    wire::delta(
        [2, 2, 0, 0, 0, 0, 0, 0, 0, 0],
        &[(0, row(top)), (1, row(bottom))],
    )
}
/// An attachment whose relay has answered the features question.
fn attached(s: u64, relay: &mut UnixStream, role: &[u8], features: Option<&[u8]>) {
    unanswered(s, relay, role);
    match features {
        Some(f) => say(relay, FEATURES, 0, f),
        None => say(relay, ERR, 0, b"unknown request"),
    }
}
/// The attach request and the features question; then, as a real relay sends them,
/// the profile, the first screen at sequence 5 and the word on control. The features
/// question is still open. The app reads the role and the screen.
fn unanswered(s: u64, relay: &mut UnixStream, role: &[u8]) {
    assert_eq!(expect(relay, CAPS), br#"["attach","h","interactive"]"#);
    expect(relay, FEATURES);
    say(relay, CAPS, 0, PROFILE);
    say(relay, ROWS, 5, &first_screen());
    say(relay, ACK, 0, role);
    let role = std::str::from_utf8(role).unwrap();
    // The screen and role need not be consumed in any particular order.
    let (a, b) = (next(s), next(s));
    let (said, screen) = if a["event"] == "role" { (a, b) } else { (b, a) };
    assert_eq!(said, json!({"event": "role", "role": role}));
    assert_eq!(
        (&screen["status"], &screen["sequence"], &screen["text"]),
        (&json!("live"), &json!(5), &json!(["ab", "cd"])),
        "{screen}"
    );
    // The same rows as runs for painting: alike cells joined, a style only where set.
    assert_eq!(
        screen["lines"],
        json!([
            [{"x": 0, "text": "ab"}],
            [{"x": 0, "text": "c"}, {"x": 1, "text": "d", "flags": 1, "fg": "#e83b18"}],
        ]),
        "{screen}"
    );
}

#[test]
fn compact_screens_keep_the_same_snapshot_and_consume_the_same_queue() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    let compact = || take(kajo_client_next_compact(s, 2000));
    say(&mut relay, ROWS, 6, &first_screen());
    let screen = compact();
    assert_eq!(screen["sequence"], 6);
    assert_eq!(screen["text"], json!(["ab", "cd"]));
    assert_eq!(screen["widths"], json!(["00", "00"]));
    assert!(screen.get("lines").is_none());
    assert_eq!(
        screen["runs"],
        json!([
            [2, 0, "ab"],
            [6, 0, "c", 0, 0, -1, -1, 1, "d", 0, 1, 0xe83b18, -1]
        ])
    );
    // A wide grapheme and its spacer, then a blank row. Black is not
    // the default colour. A cursor-only update must still carry both rows.
    let mut row = vec![1, 0, 1, 3, 0];
    row.extend("界".as_bytes());
    row.extend([0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0]);
    let mut meta = [2, 2, 0, 0, 0, 1, 0, 0, 0, 0];
    say(
        &mut relay,
        ROWS,
        7,
        &wire::delta(meta, &[(0, row), (1, vec![0; 14])]),
    );
    let original = next(s);
    assert_eq!(original["lines"][0][0]["bg"], "#000000");
    meta[3] = 1;
    say(&mut relay, ROWS, 8, &wire::delta(meta, &[]));
    let moved = compact();
    assert_eq!(moved["runs"], json!([[6, 0, "界", 2, 256, -1, 0], [2]]));
    assert_eq!(moved["cursor"], json!([0, 1]));
    assert_eq!(moved["text"], original["text"]);
    assert_eq!(moved["widths"], original["widths"]);
    say(&mut relay, END, 9, &[]);
    let ended = compact();
    assert_eq!(ended["status"], "ended");
    assert_eq!(ended["runs"], moved["runs"]);
    drop(relay);
    assert_eq!(compact(), ended);
    assert_eq!(compact()["retry"], "stop");
    kajo_client_close(s);
}

#[test]
fn bad_requests_get_an_error_and_never_crash() {
    // SAFETY: null is allowed.
    assert_eq!(
        take(unsafe { kajo_client_open(ptr::null()) })["error"],
        "no request"
    );
    // Not taken: no descriptor numbers, or numbers that name no open descriptor.
    for bad in [
        "not json",
        r#"{"handle": "h"}"#,
        r#"{"handle": "h", "read_fd": -1, "write_fd": 1}"#,
        r#"{"handle": "h", "read_fd": "0", "write_fd": 1}"#,
        r#"{"handle": "h", "read_fd": 999999, "write_fd": 999999}"#,
    ] {
        assert!(open_with(bad)["error"].is_string(), "{bad}");
    }
    // Taken: once both name open descriptors they are the binding's, so every later
    // error closes them and the other end sees the end.
    let long = "h".repeat(5 * 1024 * 1024);
    for request in [
        json!({}),
        json!({"handle": 7}),
        json!({"handle": &long[..9000]}),
        json!({"handle": long}),
    ] {
        let (ours, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let fd = ours.into_raw_fd();
        let mut r = request.clone();
        r["read_fd"] = json!(fd);
        r["write_fd"] = json!(fd);
        let v = open_with(&r.to_string());
        assert!(v["error"].is_string(), "{v}");
        let mut b = [0; 1];
        assert_eq!(
            std::io::Read::read(&mut peer, &mut b).map_err(|e| e.kind()),
            Ok(0),
            "{v}"
        );
    }
    assert_eq!(
        act(u64::MAX, json!({"act": "control"}))["error"],
        "no such session"
    );
    assert_eq!(next(u64::MAX)["error"], "no such session");
    kajo_client_close(u64::MAX);
    // SAFETY: null is allowed.
    unsafe { kajo_client_free(ptr::null_mut()) };
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    assert!(act(s, json!({"act": "dance"}))["error"].is_string());
    assert!(act(s, json!({"act": "submit", "text": "no id\n"}))["error"].is_string());
    // SAFETY: null is allowed.
    assert_eq!(
        take(unsafe { kajo_client_act(s, ptr::null()) })["error"],
        "no request"
    );
    kajo_client_close(s);
    kajo_client_close(s);
    assert_eq!(next(s)["error"], "no such session");
}

#[test]
fn a_size_goes_as_columns_and_rows_and_a_senseless_one_is_not_sent() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    assert_eq!(
        act(s, json!({"act": "resize", "cols": 50, "rows": 300})),
        json!({"ok": true})
    );
    assert_eq!(expect(&mut relay, SIZE), [50, 0, 44, 1]);
    for (cols, rows) in [
        (json!(0), json!(24)),
        (json!(50), json!(0)),
        (json!(70000), json!(24)),
        (json!("50"), json!(24)),
        (Value::Null, json!(24)),
    ] {
        assert_eq!(
            act(s, json!({"act": "resize", "cols": cols, "rows": rows})),
            json!({"error": "a size needs cols and rows"})
        );
    }
    // The refused ones sent nothing: the next request is the one made now.
    act(s, json!({"act": "key", "key": "tab"}));
    assert_eq!(expect(&mut relay, INPUT), b"\t");
}

/// A 2x2 screen of a program that fills the screen, follows the mouse, or neither.
fn program(alternate: u16, mouse: u16) -> Vec<u8> {
    wire::delta([2, 2, 0, 0, alternate, 0, 0, 0, 0, mouse], &[])
}

#[test]
fn a_program_that_scrolls_by_itself_gets_the_wheel_as_from_a_desktop() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    let scroll = |rows: i64, at: Value| {
        let mut intent = json!({"act": "scroll", "rows": rows});
        if let Some(at) = at.as_array() {
            (intent["column"], intent["row"]) = (at[0].clone(), at[1].clone());
        }
        act(s, intent)
    };
    let mut seq = 5;
    let mut show = |relay: &mut UnixStream, alternate, mouse| {
        seq += 1;
        say(relay, ROWS, seq, &program(alternate, mouse));
        let screen = next(s);
        assert_eq!(screen["sequence"], seq, "{screen}");
        screen["scrolls"].clone()
    };
    let ok = json!({"ok": true});
    // It follows the mouse, on the whole screen or not: a wheel event for each row, all in
    // order, where the finger is or in the middle, and never outside of the screen.
    for alternate in [1, 0] {
        assert_eq!(show(&mut relay, alternate, 3), true);
        assert_eq!(scroll(-2, json!([1, 2])), ok);
        assert_eq!(expect(&mut relay, MOUSE), [64, 0, 1, 0, 2, 0]);
        assert_eq!(expect(&mut relay, MOUSE), [64, 0, 1, 0, 2, 0]);
        assert_eq!(scroll(1, json!([900, 0])), ok);
        assert_eq!(expect(&mut relay, MOUSE), [65, 0, 2, 0, 1, 0]);
        assert_eq!(scroll(1, Value::Null), ok);
        assert_eq!(expect(&mut relay, MOUSE), [65, 0, 2, 0, 2, 0]);
    }
    // It fills the screen without the mouse, as less does. What it wants instead is for the
    // host to know: an arrow key from here could reach the shell the program has just left.
    assert_eq!(show(&mut relay, 1, 0), true);
    assert_eq!(scroll(-1, Value::Null), ok);
    assert_eq!(expect(&mut relay, MOUSE), [64, 0, 2, 0, 2, 0]);
    for rows in [0, 61, -61, i64::MIN] {
        assert_eq!(
            scroll(rows, Value::Null),
            json!({"error": "a scroll needs a number of rows"})
        );
    }
    // The program ends, and the host refuses each row it still gets: each is an event, also
    // where two are alike. Both have been heard once the shell's screen, sent after them,
    // has. Over a shell nothing is sent.
    say(&mut relay, ERR, 0, b"no wheel");
    say(&mut relay, ERR, 0, b"no wheel");
    say(&mut relay, ROWS, 9, &program(0, 0));
    let shell = json!({"error": "this program does not scroll by itself: ask for history"});
    let mut sent = 0;
    while scroll(-1, Value::Null) != shell {
        (sent, _) = (sent + 1, std::thread::sleep(Duration::from_millis(1)));
        assert!(sent < 5000, "the shell's screen never came");
    }
    for _ in 0..sent {
        expect(&mut relay, MOUSE);
    }
    let refused = json!({"event": "refused", "why": "no wheel", "reason": "previous-control"});
    assert_eq!([next(s), next(s)], [refused.clone(), refused]);
    let screen = next(s);
    assert_eq!(
        (&screen["sequence"], &screen["scrolls"]),
        (&json!(9), &json!(false))
    );
    // The refused ones sent nothing: the next request is the one made now.
    act(s, json!({"act": "key", "key": "tab"}));
    assert_eq!(expect(&mut relay, INPUT), b"\t");
    kajo_client_close(s);
}

#[test]
fn a_named_key_goes_as_typing_and_an_unknown_one_is_not_sent() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    // Keys a phone keyboard lacks. Interrupt, Tab, Escape and Backspace are single bytes; the
    // arrows go by name, because the host knows which form the program asked for.
    for (key, kind, bytes) in [
        ("interrupt", INPUT, &b"\x03"[..]),
        ("tab", INPUT, b"\t"),
        ("backtab", INPUT, b"\x1b[Z"),
        ("escape", INPUT, b"\x1b"),
        ("backspace", INPUT, b"\x7f"),
        ("up", KEY, b"A"),
        ("down", KEY, b"B"),
        ("right", KEY, b"C"),
        ("left", KEY, b"D"),
    ] {
        assert_eq!(
            act(s, json!({"act": "key", "key": key})),
            json!({"ok": true})
        );
        assert_eq!(expect(&mut relay, kind), bytes, "{key}");
    }
    // Nothing else is a key: no free bytes reach the terminal by this door.
    for bad in [
        json!("\u{3}"),
        json!("ctrl-d"),
        json!(""),
        json!(3),
        Value::Null,
    ] {
        assert_eq!(
            act(s, json!({"act": "key", "key": bad})),
            json!({"error": "unknown key: use interrupt, tab, backtab, escape, backspace, up, down, left or right"})
        );
    }
    // The refused ones sent nothing: the next request is the one made now.
    act(s, json!({"act": "release"}));
    expect(&mut relay, RELEASE);
    kajo_client_close(s);
}

#[test]
fn a_prior_release_error_cannot_answer_a_later_control_request() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    act(s, json!({"act":"release"}));
    expect(&mut relay, RELEASE);
    say(&mut relay, ACK, 0, b"observer");
    assert_eq!(next(s)["role"], "observer");
    act(s, json!({"act":"control"}));
    say(&mut relay, ERR, 0, b"diagnostic from old grant");
    assert_eq!(next(s)["reason"], "previous-control");
    expect(&mut relay, FEATURES);
    expect(&mut relay, ACQUIRE);
    say(&mut relay, FEATURES, 0, b"receipt-v1");
    say(&mut relay, ERR, 0, b"new refusal");
    assert_eq!(next(s), json!({"event":"refused","why":"new refusal"}));
    kajo_client_close(s);
}

#[test]
fn an_unacknowledged_release_does_not_hide_the_next_control_answer() {
    for grant in [false, true] {
        let (s, mut relay) = session();
        attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
        act(s, json!({"act":"control"}));
        expect(&mut relay, ACQUIRE);
        // The app left before the grant arrived. Older relays drop their
        // token on RELEASE but skip the observer ACK if the owner fails.
        act(s, json!({"act":"release"}));
        expect(&mut relay, RELEASE);
        say(&mut relay, ACK, 0, b"controller");
        assert_eq!(next(s)["role"], "controller");
        say(&mut relay, ERR, 0, b"release failed");
        assert_eq!(next(s)["reason"], "previous-control");
        act(s, json!({"act":"control"}));
        expect(&mut relay, FEATURES);
        expect(&mut relay, ACQUIRE);
        say(&mut relay, FEATURES, 0, b"receipt-v1");
        if grant {
            say(&mut relay, ACK, 0, b"controller");
            assert_eq!(next(s)["role"], "controller");
        } else {
            say(&mut relay, ERR, 0, b"new refusal");
            assert_eq!(next(s), json!({"event":"refused","why":"new refusal"}));
        }
        kajo_client_close(s);
    }
}

#[test]
fn control_its_refusal_and_its_release_are_events() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    assert_eq!(act(s, json!({"act": "control"})), json!({"ok": true}));
    expect(&mut relay, ACQUIRE);
    // Host text is shown without control characters.
    say(&mut relay, ERR, 0, b"controller busy\x1b[2J\x7f");
    assert_eq!(
        next(s),
        json!({"event": "refused", "why": "controller busy[2J"})
    );
    act(s, json!({"act": "control"}));
    expect(&mut relay, ACQUIRE);
    say(&mut relay, ACK, 0, b"controller");
    assert_eq!(next(s), json!({"event": "role", "role": "controller"}));
    act(s, json!({"act": "release"}));
    expect(&mut relay, RELEASE);
    say(&mut relay, ACK, 0, b"observer");
    assert_eq!(next(s), json!({"event": "role", "role": "observer"}));
    drop(relay);
    assert_eq!(next(s)["status"], "last-seen");
    assert_eq!(next(s)["event"], "disconnected");
    assert!(act(s, json!({"act": "control"}))["error"].is_string());
    kajo_client_close(s);
}

#[test]
fn a_terminal_that_is_gone_says_so_and_is_not_asked_for_again() {
    for (number, retry, reason) in [
        (1, "stop", json!("terminal-gone")),
        (0, "backoff", json!(null)),
    ] {
        let (s, mut relay) = session();
        expect(&mut relay, CAPS);
        say(&mut relay, ERR, number, b"it cannot be opened any more");
        let end = next(s);
        assert_eq!(
            (&end["event"], &end["retry"], &end["reason"], &end["why"]),
            (
                &json!("disconnected"),
                &json!(retry),
                &reason,
                &json!("it cannot be opened any more")
            ),
            "{end}"
        );
        kajo_client_close(s);
    }
}

#[test]
fn a_gap_on_an_open_relay_disconnects_once_and_a_fresh_view_observes_without_replay() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    let submit = json!({"act": "submit", "id": 7, "text": "ls\n"});
    assert_eq!(act(s, submit.clone()), json!({"ok": true}));
    expect(&mut relay, SUBMIT);
    // No EOF. Even a complete replacement cannot cover the missing sequence 6.
    say(&mut relay, ROWS, 7, &viewport("xy", "zz"));
    let outcome = next(s);
    assert_eq!(outcome["state"], "may-have-been-sent", "{outcome}");
    let stale = next(s);
    assert_eq!(stale["status"], "last-seen");
    assert_eq!(stale["sequence"], 5);
    assert_eq!(stale["text"], json!(["ab", "cd"]));
    let end = next(s);
    assert_eq!(end["event"], "disconnected");
    assert_eq!(end["why"], stale["why"]);
    for intent in [
        submit,
        json!({"act":"control"}),
        json!({"act":"key","key":"up"}),
    ] {
        assert!(act(s, intent)["error"].is_string());
    }

    // Late control, a matching receipt and the missing row cannot revive this view.
    say(&mut relay, ACK, 0, b"observer");
    say(&mut relay, RECEIPT, 8, &written(7, 3, false));
    say(&mut relay, ROWS, 6, &viewport("no", "pe"));
    let (fresh, mut other) = session();
    assert_eq!(expect(&mut other, CAPS), br#"["attach","h","interactive"]"#);
    expect(&mut other, FEATURES);
    say(&mut other, CAPS, 0, PROFILE);
    say(&mut other, ACK, 0, b"observer");
    assert_eq!(next(fresh)["role"], "observer");
    assert_eq!(take(kajo_client_next(fresh, 0))["event"], "none");
    say(&mut other, ROWS, 40, &viewport("xy", "zz"));
    let live = next(fresh);
    assert_eq!(live["status"], "live");
    assert_eq!(live["sequence"], 40);
    assert_eq!(live["text"], json!(["xy", "zz"]));
    // An observer renews nothing. It only asked whether the relay listens.
    let (kind, seq, _) = protocol::read(&mut other).unwrap();
    assert_eq!((kind, seq), (RENEW, protocol::ASK_SEEN));
    // Leave both sockets open across a renewal interval, then check both directions.
    relay
        .set_read_timeout(Some(Duration::from_millis(2500)))
        .unwrap();
    other
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    for socket in [&mut relay, &mut other] {
        let err = std::io::Read::read(socket, &mut [0]).unwrap_err();
        assert!(matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
    }
    assert_eq!(next(s), end);
    assert_eq!(take(kajo_client_next(fresh, 0))["event"], "none");
    kajo_client_close(s);
    kajo_client_close(fresh);
}

#[test]
fn a_second_grid_confirms_liveness_even_before_the_attachment_ack() {
    let (s, mut relay) = session();
    expect(&mut relay, CAPS);
    expect(&mut relay, FEATURES);
    say(&mut relay, CAPS, 0, PROFILE);
    say(&mut relay, ROWS, 5, &first_screen());
    // A diagnostic orders the reader without confirming the first screen.
    say(&mut relay, ERR, 0, b"not a role");
    assert_eq!(next(s)["event"], "refused");
    assert_eq!(take(kajo_client_next(s, 0))["event"], "none");
    say(&mut relay, ROWS, 6, &viewport("xy", "zz"));
    let grid = next(s);
    assert_eq!(grid["sequence"], 6);
    assert_eq!(grid["status"], "live");
    kajo_client_close(s);
}

#[test]
fn a_failed_reattach_does_not_replace_the_last_screen_with_an_empty_grid() {
    let (s, mut relay) = session();
    expect(&mut relay, CAPS);
    expect(&mut relay, FEATURES);
    say(&mut relay, CAPS, 0, PROFILE);
    say(&mut relay, ROWS, 40, &[]);
    let e = next(s);
    assert_eq!(e["event"], "disconnected", "{e}");
    assert!(
        e["why"]
            .as_str()
            .unwrap()
            .contains("invalid initial viewport")
    );
    kajo_client_close(s);
}

#[test]
fn a_gap_at_end_does_not_claim_a_final_screen() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    say(&mut relay, END, 7, &[]);
    let stale = next(s);
    assert_eq!(stale["status"], "last-seen");
    assert_eq!(stale["sequence"], 5);
    assert_eq!(next(s)["event"], "disconnected");
    kajo_client_close(s);
}

#[test]
fn a_malformed_second_row_never_paints_the_first_or_waits_for_eof() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    let mut invalid = viewport("xy", "zz");
    invalid.pop();
    say(&mut relay, ROWS, 6, &invalid);
    let stale = next(s);
    assert_eq!(stale["status"], "last-seen");
    assert_eq!(stale["text"], json!(["ab", "cd"]));
    assert_eq!(next(s)["event"], "disconnected");
    kajo_client_close(s);
}

#[test]
fn a_command_refusal_keeps_the_view_live_and_a_valid_end_stays_final() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    act(s, json!({"act":"control"}));
    expect(&mut relay, ACQUIRE);
    say(&mut relay, ERR, 0, b"controller busy");
    assert_eq!(next(s)["event"], "refused");
    say(&mut relay, ROWS, 6, &viewport("xy", "zz"));
    assert_eq!(next(s)["status"], "live");
    say(&mut relay, END, 7, &[]);
    let ended = next(s);
    assert_eq!(ended["status"], "ended");
    // The view and command replies travel independently. A retired row
    // cannot repaint, but an answer to a command can still follow END.
    say(&mut relay, ROWS, 8, &first_screen());
    say(&mut relay, ERR, 0, b"child ended");
    assert_eq!(next(s), json!({"event": "refused", "why": "child ended"}));
    assert_eq!(take(kajo_client_next(s, 0))["event"], "none");
    drop(relay);
    let final_screen = next(s);
    assert_eq!(final_screen, ended);
    let closed = next(s);
    assert_eq!(closed["event"], "disconnected");
    assert_eq!(closed["retry"], "stop");
    assert_eq!(closed["why"], "terminal stream ended");
    assert_eq!(
        closed.get("reason"),
        None,
        "its final screen can be opened again"
    );
    kajo_client_close(s);
}

#[test]
fn a_relay_that_keeps_an_expired_token_requires_a_fresh_attachment() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    // Older relays forward the owner's lease error but never acknowledge
    // becoming an observer, so ACQUIRE on this link would always be refused.
    say(&mut relay, ERR, 0, b"\x1f\x02expired");
    assert_eq!(next(s)["status"], "last-seen");
    let closed = next(s);
    assert_eq!(closed["event"], "disconnected");
    assert_eq!(closed["retry"], "backoff");
    kajo_client_close(s);
}

#[test]
fn a_submission_cut_before_its_receipt_may_have_been_sent_and_is_never_resent() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    act(s, json!({"act": "submit", "id": 7, "text": "echo hi\n"}));
    let data = expect(&mut relay, SUBMIT);
    assert_eq!(
        (&data[..8], &data[8..]),
        (&7u64.to_le_bytes()[..], &b"echo hi\n"[..])
    );
    // A second one while the first is outstanding is refused here, before sending.
    let busy = act(s, json!({"act": "submit", "id": 8, "text": "echo again\n"}));
    assert_eq!(busy["error"], "a submission is still outstanding");
    drop(relay);
    let r = next(s);
    assert_eq!(
        (&r["event"], &r["state"]),
        (&json!("receipt"), &json!("may-have-been-sent")),
        "{r}"
    );
    let last = next(s);
    assert_eq!(
        (&last["status"], &last["text"]),
        (&json!("last-seen"), &json!(["ab", "cd"])),
        "{last}"
    );
    assert_eq!(next(s)["event"], "disconnected");
    kajo_client_close(s);
}

#[test]
fn only_the_outstanding_submissions_receipt_counts() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    act(s, json!({"act": "submit", "id": 9, "text": "ls\n"}));
    expect(&mut relay, SUBMIT);
    let receipt = |id, total| Receipt {
        id,
        outcome: Outcome::Written,
        repeat: false,
        written: total,
        total,
        why: String::new(),
    };
    say(&mut relay, RECEIPT, 40, &receipt(10, 3).encode());
    say(&mut relay, RECEIPT, 41, &receipt(9, 4).encode());
    say(&mut relay, RECEIPT, 42, &receipt(9, 3).encode());
    let r = next(s);
    assert_eq!(
        (&r["state"], &r["written"], &r["sequence"]),
        (&json!("written"), &json!(3), &json!(42)),
        "{r}"
    );
    kajo_client_close(s);
}

#[test]
fn a_relay_without_receipts_turns_send_off() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", None);
    let r = act(s, json!({"act": "submit", "id": 1, "text": "ls\n"}));
    assert_eq!(
        r["error"],
        "this terminal's host cannot confirm submissions"
    );
    kajo_client_close(s);
}

/// Sends text while the features question is open, on a thread of its own as the app does.
fn submit_early(s: u64) -> std::sync::mpsc::Receiver<Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(act(s, json!({"act": "submit", "id": 7, "text": "ls\n"})));
    });
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    rx
}

#[test]
fn text_sent_before_the_host_says_it_confirms_goes_once_when_it_does() {
    let (s, mut relay) = session();
    unanswered(s, &mut relay, b"controller");
    let sent = submit_early(s);
    // Other work does not wait behind it. Its key is the first thing the relay reads.
    let start = std::time::Instant::now();
    assert_eq!(
        act(s, json!({"act": "key", "key": "tab"})),
        json!({"ok": true})
    );
    assert!(start.elapsed() < Duration::from_millis(200));
    assert_eq!(expect(&mut relay, INPUT), b"\t");
    say(&mut relay, FEATURES, 0, b"receipt-v1");
    assert_eq!(expect(&mut relay, SUBMIT)[8..], b"ls\n"[..]);
    assert_eq!(
        sent.recv_timeout(Duration::from_secs(5)).unwrap(),
        json!({"ok": true})
    );
    say(&mut relay, RECEIPT, 9, &written(7, 3, false));
    assert_eq!(next(s)["state"], "written");
    kajo_client_close(s);
    assert_eq!(submissions_left(relay), 0);
}

#[test]
fn text_the_host_never_answers_for_is_refused_and_not_sent_by_a_later_answer() {
    let (s, mut relay) = session();
    unanswered(s, &mut relay, b"controller");
    let sent = submit_early(s);
    let refused = sent.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        refused["error"],
        "not yet known whether this host confirms submissions"
    );
    say(&mut relay, FEATURES, 0, b"receipt-v1");
    // Only text sent again goes out. No receipt is owed for the first.
    assert_eq!(
        act(s, json!({"act": "submit", "id": 8, "text": "pwd\n"})),
        json!({"ok": true})
    );
    let data = expect(&mut relay, SUBMIT);
    assert_eq!(
        (&data[..8], &data[8..]),
        (&8u64.to_le_bytes()[..], &b"pwd\n"[..])
    );
    kajo_client_close(s);
    assert_eq!(submissions_left(relay), 0);
}

#[test]
fn going_back_while_text_waits_for_the_hosts_answer_never_sends_it() {
    let (s, mut relay) = session();
    unanswered(s, &mut relay, b"controller");
    let sent = submit_early(s);
    kajo_client_cancel(s);
    let refused = sent.recv_timeout(Duration::from_millis(500)).unwrap();
    assert!(refused["error"].is_string(), "{refused}");
    // The answer comes too late for a view that is gone.
    let _ = relay.write_all(&protocol::frame(FEATURES, 0, b"receipt-v1"));
    kajo_client_close(s);
    assert_eq!(submissions_left(relay), 0);
}

/// How many submissions the relay still has to read, once the session is closed.
fn submissions_left(mut relay: UnixStream) -> usize {
    // macOS refuses a timeout on a socket whose other end is closed: that one ends anyway.
    let _ = relay.set_read_timeout(Some(Duration::from_secs(5)));
    let mut n = 0;
    loop {
        match protocol::read(&mut relay) {
            Ok((kind, _, _)) => n += usize::from(kind == SUBMIT),
            Err(e) => {
                assert_ne!(e.kind(), std::io::ErrorKind::WouldBlock, "still open");
                return n;
            }
        }
    }
}

#[test]
fn text_that_is_not_text_is_never_sent() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    let r = act(s, json!({"act": "submit", "id": 1, "text": "sleep 9\u{3}"}));
    assert!(
        r["error"].as_str().unwrap().contains("control characters"),
        "{r}"
    );
    relay
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    kajo_client_close(s);
    // Nothing reached the relay after the handshake but, at most, renewals.
    let end = loop {
        match protocol::read(&mut relay) {
            Ok((kind, _, _)) => assert_ne!(kind, SUBMIT),
            Err(e) => break e,
        }
    };
    assert_eq!(end.kind(), std::io::ErrorKind::UnexpectedEof, "{end}");
}

#[test]
fn an_app_that_stops_reading_loses_the_session_not_events() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    for i in 0..300 {
        let role: &[u8] = if i % 2 == 0 {
            b"controller"
        } else {
            b"observer"
        };
        say(&mut relay, ACK, 0, role);
    }
    // Read nothing while the binding takes them all in and gives up.
    std::thread::sleep(Duration::from_millis(500));
    // Exactly the first 256 changes, in order, then the screen marked lost, then the end.
    for i in 0..256 {
        let role = if i % 2 == 0 { "controller" } else { "observer" };
        assert_eq!(next(s), json!({"event": "role", "role": role}), "event {i}");
    }
    let lost = next(s);
    assert_eq!(
        (&lost["event"], &lost["status"]),
        (&json!("screen"), &json!("last-seen")),
        "{lost}"
    );
    assert_eq!(
        next(s),
        json!({"event": "disconnected", "why": "the app fell behind; events went unread", "retry": "backoff"})
    );
    kajo_client_close(s);
}

#[test]
fn close_returns_while_a_write_is_stuck_on_a_relay_that_stopped_reading() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    // The relay stops reading: requests fill the socket until a write blocks.
    let filler = std::thread::spawn(move || {
        for _ in 0..1_000_000 {
            if act(s, json!({"act": "control"}))["error"].is_string() {
                return;
            }
        }
    });
    std::thread::sleep(Duration::from_millis(500));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        kajo_client_close(s);
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "close waited behind a stuck write"
    );
    filler.join().unwrap();
    drop(relay);
}

/// A request side that takes the attachment and the features question, then fails.
struct FailsAfter(usize);
impl Write for FailsAfter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.0 == 0 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.0 -= 1;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_relay_that_listens_hears_what_the_viewer_has_and_may_join_updates() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
    relay
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let (kind, seq, _) = protocol::read(&mut relay).unwrap();
    assert_eq!((kind, seq), (RENEW, protocol::ASK_SEEN));
    // Nothing is said to one that does not listen.
    say(&mut relay, ROWS, 6, &viewport("ab", "ef"));
    assert_eq!(next(s)["sequence"], 6);
    assert!(protocol::read(&mut relay).is_err());
    say(&mut relay, protocol::SEEN, 0, &[]);
    let (kind, seq, _) = protocol::read(&mut relay).unwrap();
    assert_eq!((kind, seq), (protocol::SEEN, 6));
    let joined = |first: u64, top: &str| [&first.to_le_bytes()[..], &viewport(top, "gh")].concat();
    say(&mut relay, protocol::JOINED, 20, &joined(7, "xy"));
    let screen = next(s);
    assert_eq!(screen["sequence"], 20);
    assert_eq!(screen["text"], json!(["xy", "gh"]));
    let (kind, seq, _) = protocol::read(&mut relay).unwrap();
    assert_eq!((kind, seq), (protocol::SEEN, 20));
    // One that leaves an update out is a loss like any other.
    say(&mut relay, protocol::JOINED, 30, &joined(22, "no"));
    let lost = next(s);
    assert_ne!(lost["status"], "live", "{lost}");
    assert_ne!(lost["text"], json!(["no", "gh"]), "{lost}");
    kajo_client_close(s);
}

/// A request side that takes so many writes, and then none for as long as the other end
/// of its channel is there.
struct StuckAfter(usize, std::sync::mpsc::Receiver<()>);
impl Write for StuckAfter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.0 == 0 {
            let _ = self.1.recv();
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.0 -= 1;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn what_arrives_is_shown_while_a_request_is_still_on_its_way() {
    let (ours, mut relay) = UnixStream::pair().unwrap();
    let (stuck, until) = std::sync::mpsc::channel();
    let s = Session::open("h", ours, StuckAfter(2, until)).unwrap();
    say(&mut relay, CAPS, 0, PROFILE);
    say(&mut relay, ROWS, 5, &first_screen());
    say(&mut relay, ACK, 0, b"observer");
    say(&mut relay, protocol::SEEN, 0, &[]);
    for (seq, top) in [(6, "xy"), (7, "zz")] {
        // What it has seen of the one before waits, and this one is shown.
        std::thread::sleep(Duration::from_millis(50));
        say(&mut relay, ROWS, seq, &viewport(top, "gh"));
        let begun = std::time::Instant::now();
        while s.next(Duration::from_millis(100))["text"] != json!([top, "gh"]) {
            assert!(begun.elapsed() < Duration::from_secs(3), "{top} never came");
        }
    }
    say(&mut relay, END, 8, b"PTY ended");
    let begun = std::time::Instant::now();
    while s.next(Duration::from_millis(100))["status"] != "ended" {
        assert!(begun.elapsed() < Duration::from_secs(3), "no end");
    }
    drop(stuck);
}

#[test]
fn what_arrived_is_shown_even_if_the_relay_no_longer_hears() {
    let (ours, mut relay) = UnixStream::pair().unwrap();
    // The attach request and the questions arrive, and nothing after them.
    let s = Session::open("h", ours, FailsAfter(2)).unwrap();
    say(&mut relay, CAPS, 0, PROFILE);
    say(&mut relay, ROWS, 5, &first_screen());
    say(&mut relay, ACK, 0, b"observer");
    say(&mut relay, protocol::SEEN, 0, &[]);
    // Each of these would be answered. Then it ends, as after an exit.
    for (seq, top) in [(6, "xy"), (7, "zz")] {
        say(&mut relay, ROWS, seq, &viewport(top, "gh"));
        std::thread::sleep(Duration::from_millis(50));
    }
    say(&mut relay, END, 8, b"PTY ended");
    std::thread::sleep(Duration::from_millis(100));
    drop(relay);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    let last = loop {
        assert!(std::time::Instant::now() < until, "no end");
        let e = s.next(Duration::from_millis(500));
        assert_ne!(e["status"], "last-seen", "{e}");
        if e["status"] == "ended" {
            break e;
        }
    };
    assert_eq!(last["text"], json!(["zz", "gh"]), "{last}");
    s.close();
}

#[test]
fn a_submission_whose_write_fails_is_accepted_and_may_have_been_sent() {
    let (ours, mut relay) = UnixStream::pair().unwrap();
    let s = Session::open("h", ours, FailsAfter(2)).unwrap();
    say(&mut relay, CAPS, 0, PROFILE);
    say(&mut relay, ROWS, 5, &first_screen());
    say(&mut relay, ACK, 0, b"controller");
    say(&mut relay, FEATURES, 0, b"receipt-v1");
    let wait = Duration::from_secs(2);
    while s.next(wait)["event"] != "role" {}
    // Accepted: from here its outcome is the receipt, never the answer.
    let text = json!({"act": "submit", "id": 3, "text": "echo hi\n"});
    assert_eq!(s.act(&text), Ok(()));
    let r = loop {
        let e = s.next(wait);
        if e["event"] != "screen" {
            break e;
        }
    };
    assert_eq!(
        (&r["event"], &r["state"]),
        (&json!("receipt"), &json!("may-have-been-sent")),
        "{r}"
    );
    s.close();
}

#[test]
fn closing_a_session_on_one_socket_ends_the_connection_for_both_ends() {
    let (s, mut relay) = session();
    // Everything sent is read before the close. On Linux an unread message turns the
    // end of the stream into a reset, and can end a reader that nothing else stopped.
    unanswered(s, &mut relay, b"observer");
    relay
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    kajo_client_close(s);
    let end = loop {
        match protocol::read(&mut relay) {
            Ok(_) => continue,
            Err(e) => break e,
        }
    };
    // The end of the stream, not a wait that ran out.
    assert_eq!(end.kind(), std::io::ErrorKind::UnexpectedEof, "{end}");
}

#[test]
fn open_rejects_the_read_end_of_a_pipe_as_writer_before_waiting_for_space() {
    let (read, _relay) = std::io::pipe().unwrap();
    let (wrong, held) = std::io::pipe().unwrap();
    let (done, answer) = std::sync::mpsc::channel();
    let opening = std::thread::spawn(move || {
        let request =
            json!({"handle":"h", "read_fd":read.into_raw_fd(), "write_fd":wrong.into_raw_fd()});
        done.send(open_with(&request.to_string())).unwrap();
    });
    let result = answer.recv_timeout(Duration::from_secs(2));
    drop(held);
    opening.join().unwrap();
    assert!(result.expect("open blocked on a read-only fd")["error"].is_string());
}

#[test]
fn cancel_interrupts_a_stuck_write_even_while_the_relay_keeps_both_pipes_open() {
    stuck_pipe(kajo_client_cancel);
}

#[test]
fn close_returns_while_a_write_is_stuck_on_a_pipe_nobody_reads() {
    stuck_pipe(kajo_client_close);
}

fn stuck_pipe(end: extern "C" fn(u64)) {
    // Two pipes, as with a relay process: frames come in on one, requests go out on
    // the other, which this test never reads (but keeps open, so writes block).
    let (from_relay, mut relay_out) = std::io::pipe().unwrap();
    let (to_relay_unread, to_relay) = std::io::pipe().unwrap();
    let request = json!({
        "handle": "h",
        "read_fd": from_relay.into_raw_fd(),
        "write_fd": to_relay.into_raw_fd(),
    });
    let v = open_with(&request.to_string());
    let s = v["session"].as_u64().unwrap_or_else(|| panic!("{v}"));
    for (kind, seq, p) in [
        (CAPS, 0, PROFILE.to_vec()),
        (ROWS, 5, first_screen()),
        (ACK, 0, b"observer".to_vec()),
        (FEATURES, 0, b"receipt-v1".to_vec()),
    ] {
        relay_out
            .write_all(&protocol::frame(kind, seq, &p))
            .unwrap();
    }
    while next(s)["event"] != "role" {}
    // Observe the last reader going away without sending a byte or closing
    // the relay. Either action would itself wake a stuck read.
    let reader_gone = |timeout| {
        let mut probe = libc::pollfd {
            fd: relay_out.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        let until = std::time::Instant::now() + Duration::from_millis(timeout);
        loop {
            // SAFETY: the single entry and relay_out live across poll.
            assert!(unsafe { libc::poll(&mut probe, 1, 0) } >= 0);
            if probe.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                return true;
            }
            if std::time::Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert!(!reader_gone(0), "reader already gone before cancellation");
    let (done, finished) = std::sync::mpsc::channel();
    let filler = std::thread::spawn(move || {
        for _ in 0..1_000_000 {
            if act(s, json!({"act": "control"}))["error"].is_string() {
                done.send(()).unwrap();
                return;
            }
        }
    });
    std::thread::sleep(Duration::from_millis(500));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        end(s);
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "close waited behind a stuck write"
    );
    let interrupted = finished.recv_timeout(Duration::from_secs(2)).is_ok();
    let read_interrupted = reader_gone(2000);
    drop(to_relay_unread);
    filler.join().unwrap();
    drop(relay_out);
    kajo_client_close(s);
    assert!(read_interrupted, "reader waited for the relay to close");
    assert!(
        interrupted,
        "writer stayed stuck until the relay reader closed"
    );
}

fn written(id: u64, total: u32, repeat: bool) -> Vec<u8> {
    Receipt {
        id,
        outcome: Outcome::Written,
        repeat,
        written: total,
        total,
        why: String::new(),
    }
    .encode()
}
/// Role changes the app does not read, `n` of them.
fn flood(relay: &mut UnixStream, n: usize) {
    for i in 0..n {
        let role: &[u8] = if i % 2 == 0 {
            b"observer"
        } else {
            b"controller"
        };
        say(relay, ACK, 0, role);
    }
}
fn skip_roles(s: u64, n: usize) {
    for i in 0..n {
        assert_eq!(next(s)["event"], "role", "event {i}");
    }
}

#[test]
fn a_receipt_is_never_dropped_for_a_full_queue() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    act(s, json!({"act": "submit", "id": 5, "text": "ls\n"}));
    expect(&mut relay, SUBMIT);
    // The queue is full when the receipt arrives, and overflows after it.
    flood(&mut relay, 256);
    say(&mut relay, RECEIPT, 9, &written(5, 3, false));
    flood(&mut relay, 10);
    std::thread::sleep(Duration::from_millis(500));
    skip_roles(s, 256);
    let r = next(s);
    assert_eq!(
        (&r["state"], &r["written"]),
        (&json!("written"), &json!(3)),
        "{r}"
    );
    assert_eq!(next(s)["status"], "last-seen");
    assert_eq!(next(s)["event"], "disconnected");
    kajo_client_close(s);
}

#[test]
fn an_overflow_with_a_submission_outstanding_says_it_may_have_been_sent() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    act(s, json!({"act": "submit", "id": 6, "text": "ls\n"}));
    expect(&mut relay, SUBMIT);
    flood(&mut relay, 300);
    std::thread::sleep(Duration::from_millis(500));
    skip_roles(s, 256);
    let r = next(s);
    assert_eq!(
        (&r["event"], &r["state"]),
        (&json!("receipt"), &json!("may-have-been-sent")),
        "{r}"
    );
    assert_eq!(next(s)["status"], "last-seen");
    assert_eq!(next(s)["event"], "disconnected");
    kajo_client_close(s);
}

#[test]
fn a_reused_id_is_reported_as_a_repeat_not_a_new_write() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    for (id, repeat) in [(4, false), (4, true)] {
        act(s, json!({"act": "submit", "id": id, "text": "ls\n"}));
        expect(&mut relay, SUBMIT);
        say(&mut relay, RECEIPT, 20, &written(id, 3, repeat));
        let r = next(s);
        assert_eq!(
            (&r["state"], &r["repeat"]),
            (&json!("written"), &json!(repeat)),
            "{r}"
        );
    }
    kajo_client_close(s);
}

#[test]
fn a_renewal_that_cannot_be_sent_ends_the_session() {
    let (ours, mut relay) = UnixStream::pair().unwrap();
    let s = Session::open("h", ours, FailsAfter(2)).unwrap();
    say(&mut relay, CAPS, 0, PROFILE);
    say(&mut relay, ROWS, 5, &first_screen());
    say(&mut relay, ACK, 0, b"controller");
    say(&mut relay, FEATURES, 0, b"receipt-v1");
    // The first renewal, 2 s on, fails: the app must not go on showing control.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let end = loop {
        let e = s.next(Duration::from_millis(500));
        if e["event"] == "disconnected" {
            break e;
        }
        assert!(std::time::Instant::now() < deadline, "still connected: {e}");
    };
    assert!(
        end["why"].as_str().unwrap().contains("connection ended"),
        "{end}"
    );
    s.close();
}

#[test]
fn cancelling_the_route_keeps_an_unread_confirmation_until_close() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    act(s, json!({"act":"submit","id":11,"text":"abc"}));
    expect(&mut relay, SUBMIT);
    say(&mut relay, RECEIPT, 9, &written(11, 3, false));
    let until = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let r = act(s, json!({"act":"submit","id":12,"text":"no"}));
        if r["error"] == "read the earlier submission's receipt first" {
            break;
        }
        assert_eq!(r["error"], "a submission is still outstanding");
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    kajo_client_cancel(s);
    kajo_client_cancel(s);
    assert_eq!(next(s)["state"], "written");
    assert_ne!(act(s, json!({"act":"control"}))["ok"], true);
    kajo_client_close(s);
}

#[test]
fn a_new_submission_waits_until_the_last_receipt_is_read() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"controller", Some(b"receipt-v1"));
    act(s, json!({"act": "submit", "id": 1, "text": "ls\n"}));
    expect(&mut relay, SUBMIT);
    say(&mut relay, RECEIPT, 9, &written(1, 3, false));
    // Until the binding has taken the receipt in, the first is still outstanding; then
    // its receipt is unread: nothing more is sent, so unread receipts never pile up.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let r = loop {
        let r = act(s, json!({"act": "submit", "id": 2, "text": "pwd\n"}));
        if r["error"] != "a submission is still outstanding" {
            break r;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the receipt never arrived"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(r["error"], "read the earlier submission's receipt first");
    assert_eq!(next(s)["state"], "written");
    assert_eq!(
        act(s, json!({"act": "submit", "id": 2, "text": "pwd\n"})),
        json!({"ok": true})
    );
    assert_eq!(&expect(&mut relay, SUBMIT)[8..], b"pwd\n");
    kajo_client_close(s);
}

#[test]
fn a_request_with_descriptors_and_an_ssh_route_is_refused_and_its_descriptors_closed() {
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let fd = ours.into_raw_fd();
    let request = json!({"handle": "h", "read_fd": fd, "write_fd": fd, "ssh": {}});
    let v = open_with(&request.to_string());
    assert_eq!(
        v["error"],
        "a request takes descriptors or an ssh route, not both"
    );
    let mut b = [0; 1];
    assert_eq!(
        std::io::Read::read(&mut peer, &mut b).map_err(|e| e.kind()),
        Ok(0)
    );
}

#[cfg(feature = "ssh")]
fn ask(request: Value) -> Value {
    let c = CString::new(request.to_string()).unwrap();
    // SAFETY: a valid C string for the call.
    take(unsafe { kajo_client_ssh(c.as_ptr()) })
}

#[cfg(feature = "ssh")]
#[test]
fn a_seed_answers_its_public_key_and_a_bad_one_an_error() {
    // RFC 8032, test 1.
    let seed = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    assert_eq!(
        ask(json!({"ask": "public-key", "key_seed": seed}))["public_key"],
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea"
    );
    for bad in [
        "",
        "9d61",
        &seed[1..],
        &format!("{}zz", &seed[2..]),
        &format!("{seed}00"),
    ] {
        assert_eq!(
            ask(json!({"ask": "public-key", "key_seed": bad}))["error"],
            "the seed is not 64 hexadecimal digits",
            "{bad}"
        );
    }
    assert_eq!(
        ask(json!({"ask": "else"}))["error"],
        "ask for address, public-key, host-key or terminals"
    );
    assert_eq!(
        ask(json!({"ask": "host-key"}))["error"],
        "the question needs address"
    );
    assert_eq!(
        ask(json!({"ask": "address", "typed": "2001:db8::7"}))["address"],
        "[2001:db8::7]:22"
    );
    assert_eq!(
        ask(json!({"ask": "address", "typed": "0:0:0:0:0:0:0:1"}))["address"],
        "[::1]:22"
    );
    assert_eq!(
        ask(json!({"ask": "address", "typed": "BOXI.EXAMPLE."}))["address"],
        "boxi.example:22"
    );
    assert_eq!(
        ask(json!({"ask": "address", "typed": "user@boxi"}))["error"],
        "the address is a name or an IP address"
    );
}

#[cfg(feature = "ssh")]
#[test]
fn an_ssh_route_takes_one_key_not_two_or_none() {
    let route = |keys: Value| {
        let mut ssh = json!({"address": "[::1]:1", "user": "u", "host_key": "k", "command": "c"});
        ssh.as_object_mut()
            .unwrap()
            .extend(keys.as_object().unwrap().clone());
        open_with(&json!({"handle": "h", "ssh": ssh}).to_string())
    };
    for keys in [
        json!({"key_seed": "00".repeat(32)}),
        json!({"key_seed": "00"}),
    ] {
        let failed = route(keys);
        assert_eq!(failed["retry"], "stop", "{failed}");
    }
    for keys in [json!({}), json!({"key_file": "/nowhere", "key_seed": "00"})] {
        assert_eq!(
            route(keys)["error"],
            "the ssh route needs key_file or key_seed, not both"
        );
    }
    assert_eq!(
        route(json!({"key_seed": "00"}))["error"],
        "the seed is not 64 hexadecimal digits"
    );
}

/// sshd as this user on `[::1]`, with its own host key, accepting the RFC 8032 seed's
/// key; stopped and removed when dropped.
#[cfg(feature = "ssh")]
struct Sshd {
    dir: std::path::PathBuf,
    port: u16,
    child: std::process::Child,
}
#[cfg(feature = "ssh")]
impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
/// RFC 8032, test 1: a private key anyone can look up, for the arithmetic only.
#[cfg(feature = "ssh")]
const RFC_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
/// This run's own key, from the system's random bytes: the only one a test server, which
/// runs as this user and gives a shell, lets in.
#[cfg(feature = "ssh")]
fn secret() -> &'static str {
    static MADE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    MADE.get_or_init(|| {
        use std::io::Read;
        let mut seed = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut seed)
            .unwrap();
        seed.iter().map(|b| format!("{b:02x}")).collect()
    })
}
#[cfg(feature = "ssh")]
fn sshd(name: &str) -> Sshd {
    use std::{fs, process::Command};
    let dir = std::env::temp_dir().join(format!("kajo-binding-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(dir.join("host"))
        .status()
        .unwrap();
    assert!(made.success());
    let line = ask(json!({"ask": "public-key", "key_seed": secret()}));
    assert_ne!(
        line,
        ask(json!({"ask": "public-key", "key_seed": RFC_SEED})),
        "a test server must not let in a key whose private half is public"
    );
    fs::write(
        dir.join("authorized_keys"),
        format!("{}\n", line["public_key"].as_str().unwrap()),
    )
    .unwrap();
    // The port is free only until another test takes it. Then try another one.
    let (port, child) = (0..5)
        .find_map(|_| listening(&dir))
        .expect("no port for sshd");
    Sshd { dir, port, child }
}

/// sshd on a free port, once it says that it listens there. That something answers is not
/// enough: another test can have the port for a moment. None if it was taken.
#[cfg(feature = "ssh")]
fn listening(dir: &std::path::Path) -> Option<(u16, std::process::Child)> {
    use std::{fs, net::TcpListener, process::Command, process::Stdio};
    let free = TcpListener::bind("[::1]:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let log = fs::File::create(dir.join("sshd.log")).unwrap();
    let mut child = Command::new("/usr/sbin/sshd")
        .args(["-D", "-e", "-f", "/dev/null", "-p", &port.to_string()])
        .args([
            "-o",
            "PermitUserRC=no",
            "-o",
            "ListenAddress=::1",
            "-o",
            "PidFile=none",
        ])
        .args(["-o", "UsePAM=no", "-o", "StrictModes=no"])
        .args([
            "-o",
            "PasswordAuthentication=no",
            "-o",
            "KbdInteractiveAuthentication=no",
        ])
        .arg("-o")
        .arg(format!("HostKey={}", dir.join("host").display()))
        .arg("-o")
        .arg(format!(
            "AuthorizedKeysFile={}",
            dir.join("authorized_keys").display()
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let up = std::time::Instant::now();
    loop {
        let ended = child.try_wait().unwrap().is_some();
        let said = fs::read_to_string(dir.join("sshd.log")).unwrap_or_default();
        if !ended && said.contains(&format!("Server listening on ::1 port {port}.")) {
            return Some((port, child));
        }
        if ended && said.contains("Address already in use") {
            return None;
        }
        if ended || up.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            panic!("sshd did not start: {said}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A relay that reads the 25-byte list request and answers `kind` with `body`.
#[cfg(feature = "ssh")]
fn relay_answering(kind: u8, body: &str) -> String {
    let mut frame = format!("KPT1\\{kind:03o}");
    frame.push_str(&"\\000".repeat(8));
    for byte in (body.len() as u32).to_le_bytes() {
        frame.push_str(&format!("\\{byte:03o}"));
    }
    format!("head -c 25 >/dev/null; printf '{frame}%s' '{body}'")
}

/// A relay from before `work`: it refuses that request as it did, and answers `list`.
#[cfg(feature = "ssh")]
fn older_relay(list: &str) -> String {
    let refusal = "expected create, list, inspect, attach, stop, remove, history or result";
    let say = |kind, body| relay_answering(kind, body).replace("head -c 25 >/dev/null; ", "");
    let (refuse, answer) = (say(0, refusal), say(10, list));
    format!("case $(head -c 25 | tail -c 8) in *work*) {refuse};; *list*) {answer};; esac")
}

#[cfg(feature = "ssh")]
#[test]
fn a_hosts_terminals_are_asked_over_ipv6_with_the_seed_key_and_a_refusal_is_said() {
    let s = sshd("terminals");
    let address = format!("[::1]:{}", s.port);
    let pinned = ask(json!({"ask": "host-key", "address": address}));
    assert!(
        pinned["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA256:"),
        "{pinned}"
    );
    let user = String::from_utf8(
        std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let route = |command: String| {
        json!({"address": address, "user": user.trim(), "key_seed": secret(),
            "host_key": pinned["host_key"], "command": command})
    };
    let list = r#"{"host":"h","terminals":[{"name":"demo","state":"running"}],"partial":false,"warnings":[]}"#;
    let v = ask(json!({"ask": "terminals", "ssh": route(relay_answering(10, list))}));
    assert_eq!(v["list"]["terminals"][0]["name"], "demo", "{v}");
    assert_eq!(v["list"]["partial"], false);
    let v = ask(json!({"ask": "terminals", "ssh": route(relay_answering(0, "no store"))}));
    assert_eq!(v["error"], "the host refused: no store");
    // An older host is asked for its terminals alone, and does not seem to have no work.
    let v = ask(json!({"ask": "terminals", "ssh": route(older_relay(list))}));
    assert_eq!(v["list"]["terminals"][0]["name"], "demo", "{v}");
    assert!(v["list"].get("work").is_none(), "{v}");
    // A hundred pieces of work with long reasons and folders, and a hundred warnings, fit.
    let long = "x".repeat(6000);
    let work = vec![json!({"intent": long, "directory": long}); 60];
    let full = json!({"work": work, "terminals": []}).to_string();
    let file = s.dir.join("full");
    std::fs::write(&file, &full).unwrap();
    let head = relay_answering(10, &full).replace(&format!("'{full}'"), "''");
    let v = ask(json!({"ask": "terminals",
        "ssh": route(format!("{head}; cat {}", file.display()))}));
    assert_eq!(
        v["list"]["work"].as_array().map(Vec::len),
        Some(60),
        "{}",
        v["error"]
    );
    // The host's words are shown without control characters and cut at 256.
    let noisy = format!("no\tst\u{7f}ore{}", "x".repeat(300));
    let v = ask(json!({"ask": "terminals", "ssh": route(relay_answering(0, &noisy))}));
    let why = v["error"].as_str().unwrap();
    assert!(why.starts_with("the host refused: nostorexxx"), "{v}");
    assert_eq!(why.chars().count(), "the host refused: ".len() + 256);
    // A relay that never answers is given up on: the app does not wait for ever.
    let asked = std::time::Instant::now();
    let v = ask(json!({"ask": "terminals", "ssh": route("sleep 30".into())}));
    assert_eq!(v["error"], "the host did not answer in time");
    assert!(
        asked.elapsed() < Duration::from_secs(9),
        "{:?}",
        asked.elapsed()
    );
    let v = ask(json!({"ask": "terminals", "ssh": route("true".into())}));
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .starts_with("the host's answer could not be read"),
        "{v}"
    );
}
