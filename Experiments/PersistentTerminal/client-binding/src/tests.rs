//! The binding against a stand-in relay on a socket pair: every frame is chosen by the
//! test, so each branch is exercised exactly. tests/lifecycle.rs drives it against a
//! real host.
use super::*;
use kajo_client_core::{
    protocol::{
        self, ACK, ACQUIRE, CAPS, ERR, FEATURES, Outcome, PROFILE, RECEIPT, RELEASE, ROWS, Receipt,
        SUBMIT,
    },
    wire,
};
use std::{io::Write, os::fd::IntoRawFd, os::unix::net::UnixStream};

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
/// A session over a socket pair; the test plays the relay on the other end.
fn session() -> (u64, UnixStream) {
    let (ours, relay) = UnixStream::pair().unwrap();
    let fd = ours.into_raw_fd();
    let v = open_with(&json!({"handle": "h", "read_fd": fd, "write_fd": fd}).to_string());
    (
        v["session"].as_u64().unwrap_or_else(|| panic!("{v}")),
        relay,
    )
}
fn expect(relay: &mut UnixStream, kind: u8) -> Vec<u8> {
    let (k, _, p) = protocol::read(relay).unwrap();
    assert_eq!(k, kind, "{}", String::from_utf8_lossy(&p));
    p
}
fn say(relay: &mut UnixStream, kind: u8, seq: u64, p: &[u8]) {
    relay.write_all(&protocol::frame(kind, seq, p)).unwrap();
}
/// A 2x2 screen whose two rows read `ab` and `cd`.
fn first_screen() -> Vec<u8> {
    let row = |t: &str| {
        let mut r = vec![];
        for ch in t.chars() {
            r.extend([0, 0, 0, 1, 0, ch as u8, 0, 0]);
        }
        r
    };
    wire::delta(
        [2, 2, 0, 0, 0, 0, 0, 0, 0, 0],
        &[(0, row("ab")), (1, row("cd"))],
    )
}
/// The attach request and the features question; then, as a real relay sends them,
/// the profile, the first screen at sequence 5 and the word on control; then the answer
/// to the features question. The app reads the role and the screen.
fn attached(s: u64, relay: &mut UnixStream, role: &[u8], features: Option<&[u8]>) {
    assert_eq!(expect(relay, CAPS), br#"["attach","h","interactive"]"#);
    expect(relay, FEATURES);
    say(relay, CAPS, 0, PROFILE);
    say(relay, ROWS, 5, &first_screen());
    say(relay, ACK, 0, role);
    match features {
        Some(f) => say(relay, FEATURES, 0, f),
        None => say(relay, ERR, 0, b"unknown request"),
    }
    let role = std::str::from_utf8(role).unwrap();
    // The two come in either order: the screen can be read before the role arrives.
    let (a, b) = (next(s), next(s));
    let (said, screen) = if a["event"] == "role" { (a, b) } else { (b, a) };
    assert_eq!(said, json!({"event": "role", "role": role}));
    assert_eq!(
        (&screen["status"], &screen["sequence"], &screen["text"]),
        (&json!("live"), &json!(5), &json!(["ab", "cd"])),
        "{screen}"
    );
}

#[test]
fn bad_requests_get_an_error_and_never_crash() {
    // SAFETY: null is allowed.
    assert_eq!(
        take(unsafe { kajo_client_open(ptr::null()) })["error"],
        "no request"
    );
    for bad in [
        "not json",
        r#"{"read_fd": 0, "write_fd": 1}"#,
        r#"{"handle": "h", "read_fd": -1, "write_fd": 1}"#,
        r#"{"handle": "h", "read_fd": "0", "write_fd": 1}"#,
    ] {
        assert!(open_with(bad)["error"].is_string(), "{bad}");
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
        say(
            &mut relay,
            ACK,
            0,
            if i % 2 == 0 {
                b"controller"
            } else {
                b"observer"
            },
        );
    }
    // Read nothing while the binding takes them all in and gives up.
    std::thread::sleep(Duration::from_millis(500));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut seen = 0;
    loop {
        let e = next(s);
        if e["event"] == "disconnected" {
            assert_eq!(e["why"], "the app fell behind; events went unread");
            break;
        }
        seen += 1;
        assert!(std::time::Instant::now() < deadline && seen < 1000, "{e}");
    }
    assert!(seen <= 256 + 1, "{seen}");
    kajo_client_close(s);
}

#[test]
fn closing_a_session_on_one_socket_ends_the_connection_for_both_ends() {
    let (s, mut relay) = session();
    attached(s, &mut relay, b"observer", Some(b"receipt-v1"));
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
