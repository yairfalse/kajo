// A small Mac app that shows a terminal hosted by kajo-host through Kajo's client core
// and its C binding (docs/platform-boundary.md, step 3 part 3). Shipped nowhere.
//
// It starts no program. Either whoever launches it hands over a relay's output as its
// standard input and the relay's input as its standard output, or it reaches the host
// itself over SSH, in its own process (step 3 part 4b), and the host starts the relay.
// Its report goes to standard error.
//
//   kajo-client-app --self-test HANDLE TEXT
//   kajo-client-app --self-test HANDLE TEXT --ssh ADDRESS USER KEY_FILE HOST_KEY_FILE COMMAND
//   … [--wait-before-submit MS]   (a test's window between taking control and submitting)
//
// HOST_KEY_FILE holds the pinned host key, as a .pub file; COMMAND runs the relay there.
//
// Observes, takes control, submits TEXT, waits for the receipt and for the screen to
// settle, draws the screen in its native view off screen, releases, and prints one JSON
// report: what it drew (rows, host sequence, and how many pixels the drawing changed,
// against a drawing of the empty view), the roles it saw and the receipt, with any
// error beside them. If the connection is cut and the receipt says the submission may
// have been sent, it never sends it again: over SSH it reconnects observing and reports
// that session's role and screen (`reconnected`). Exits 0 only if it all ran and the
// receipt says written.
import AppKit
import Foundation
import KajoClient

struct Failure: Error {
    let why: String
}

/// One answer from the binding as a JSON object, freed at once.
func answer(_ p: UnsafeMutablePointer<CChar>?) -> [String: Any] {
    guard let p else { return ["error": "no answer"] }
    defer { kajo_client_free(p) }
    let object = try? JSONSerialization.jsonObject(with: Data(bytes: p, count: strlen(p)))
    return object as? [String: Any] ?? ["error": "the answer is not a JSON object"]
}

func json(_ object: [String: Any]) -> String {
    let data = (try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])) ?? Data()
    return String(decoding: data, as: UTF8.self)
}

/// One attachment through the binding; closed when it goes away.
final class Session {
    let id: UInt64

    /// `route` is either the descriptors to use or `["ssh": …]`.
    init(handle: String, route: [String: Any]) throws {
        let request = json(route.merging(["handle": handle]) { _, new in new })
        let reply = request.withCString { answer(kajo_client_open($0)) }
        guard let id = (reply["session"] as? NSNumber)?.uint64Value else {
            throw Failure(why: "open: \(reply["error"] ?? reply)")
        }
        self.id = id
    }

    func act(_ intent: [String: Any]) throws {
        let reply = json(intent).withCString { answer(kajo_client_act(id, $0)) }
        if let why = reply["error"] {
            throw Failure(why: "\(intent["act"] ?? "act"): \(why)")
        }
    }

    func next(_ milliseconds: UInt32) -> [String: Any] {
        answer(kajo_client_next(id, milliseconds))
    }

    deinit {
        kajo_client_close(id)
    }
}

/// The native view: the latest screen's rows in a monospaced font.
final class TerminalView: NSView {
    private(set) var rows: [String] = []
    private(set) var sequence: Int = -1
    /// What the client may say about the rows: live, ended, last-seen, …
    private(set) var status = ""
    private let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)

    override var isFlipped: Bool { true }

    func show(_ screen: [String: Any]) {
        rows = screen["text"] as? [String] ?? []
        sequence = (screen["sequence"] as? NSNumber)?.intValue ?? -1
        status = screen["status"] as? String ?? ""
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.textBackgroundColor.setFill()
        bounds.fill()
        let attributes: [NSAttributedString.Key: Any] = [
            .font: font, .foregroundColor: NSColor.textColor,
        ]
        let line = font.ascender - font.descender + font.leading
        for (i, row) in rows.enumerated() {
            (row as NSString).draw(
                at: NSPoint(x: 4, y: 4 + CGFloat(i) * line), withAttributes: attributes)
        }
    }

    /// Draws into a bitmap, off screen, and counts the pixels that differ from the
    /// background (the corner, where nothing is drawn); -1 if it could not draw.
    func render() -> Int {
        guard let rep = bitmapImageRepForCachingDisplay(in: bounds) else { return -1 }
        cacheDisplay(in: bounds, to: rep)
        guard let data = rep.bitmapData, rep.bitsPerPixel % 8 == 0 else { return -1 }
        let size = rep.bitsPerPixel / 8
        let background = Array(UnsafeBufferPointer(start: data, count: size))
        var ink = 0
        for y in 0..<rep.pixelsHigh {
            for x in 0..<rep.pixelsWide {
                let pixel = data + y * rep.bytesPerRow + x * size
                if (0..<size).contains(where: { pixel[$0] != background[$0] }) {
                    ink += 1
                }
            }
        }
        return ink
    }
}

/// Runs the self-test. The report always carries what was learned, the receipt above
/// all: a failure later on (the connection ending, say) adds its error, never hides it.
func selfTest(
    handle: String, text: String, route: [String: Any], waitBeforeSubmit: UInt32
) -> [String: Any] {
    var result: [String: Any] = [:]
    var roles: [String] = []
    var receipt: [String: Any]?
    do {
        let session = try Session(handle: handle, route: route)
        let view = TerminalView(frame: NSRect(x: 0, y: 0, width: 800, height: 420))
        let blank = view.render()
        /// Reads events, the view always taking the latest screen, until `done` or 10 s;
        /// each wait for an event lasts up to `wait` milliseconds.
        func until(_ what: String, wait: UInt32 = 500, _ done: ([String: Any]) -> Bool) throws {
            let end = Date().addingTimeInterval(10)
            while Date() < end {
                let event = session.next(wait)
                switch event["event"] as? String {
                case "screen": view.show(event)
                case "role": roles.append(event["role"] as? String ?? "?")
                case "receipt": receipt = event
                case "refused", "disconnected":
                    throw Failure(why: "waiting for \(what): \(json(event))")
                default: break
                }
                if let why = event["error"] {
                    throw Failure(why: "waiting for \(what): \(why)")
                }
                if done(event) { return }
            }
            throw Failure(why: "timed out waiting for \(what)")
        }
        try until("the first screen") { _ in !roles.isEmpty && view.sequence >= 0 }
        try session.act(["act": "control"])
        try until("control") { _ in roles.last == "controller" }
        // A progress line before the report: a test can hold the connection only once
        // the app has heard it has control.
        report(["progress": "controller"])
        // A test's window to hold the connection between taking control and submitting.
        Thread.sleep(forTimeInterval: Double(waitBeforeSubmit) / 1000)
        try session.act(["act": "submit", "id": UInt64.random(in: 1...(1 << 53)), "text": text])
        try until("the receipt") { _ in receipt != nil }
        // Quiet for 1.5 s, as `kajo terminal watch --quiet 1500` waits.
        try until("a quiet screen", wait: 1500) { event in event["event"] as? String == "none" }
        let ink = view.render()
        result["drawn"] = [
            "sequence": view.sequence, "rows": view.rows, "ink": ink, "blank_ink": blank,
        ]
        if ink < 0 || blank < 0 {
            throw Failure(why: "the view could not draw")
        }
        try session.act(["act": "release"])
        try until("release") { _ in roles.last == "observer" }
    } catch let failure as Failure {
        result["error"] = failure.why
    } catch {
        result["error"] = "\(error)"
    }
    result["roles"] = roles
    result["receipt"] = receipt ?? [:]
    // A submission that may have been sent is never sent again. Over SSH the app can
    // reach the host again itself: it reconnects observing, shows the screen, and stops.
    if receipt?["state"] as? String == "may-have-been-sent", route["ssh"] != nil {
        result["reconnected"] = reconnect(handle: handle, route: route)
    }
    return result
}

/// A fresh session, observing: its role and first screen, or why there is none.
func reconnect(handle: String, route: [String: Any]) -> [String: Any] {
    do {
        let session = try Session(handle: handle, route: route)
        let view = TerminalView(frame: NSRect(x: 0, y: 0, width: 800, height: 420))
        var role: String?
        let end = Date().addingTimeInterval(10)
        while Date() < end, role == nil || view.sequence < 0 {
            let event = session.next(500)
            switch event["event"] as? String {
            case "screen": view.show(event)
            case "role": role = event["role"] as? String
            case "refused", "disconnected": return ["error": json(event)]
            default: break
            }
            if let why = event["error"] {
                return ["error": "\(why)"]
            }
        }
        guard let role, view.sequence >= 0 else { return ["error": "timed out reconnecting"] }
        return ["role": role, "status": view.status, "sequence": view.sequence, "rows": view.rows]
    } catch let failure as Failure {
        return ["error": failure.why]
    } catch {
        return ["error": "\(error)"]
    }
}

func report(_ object: [String: Any]) {
    FileHandle.standardError.write(Data((json(object) + "\n").utf8))
}

let arguments = CommandLine.arguments
let usage =
    "usage: kajo-client-app --self-test HANDLE TEXT [--ssh ADDRESS USER KEY_FILE HOST_KEY_FILE COMMAND] [--wait-before-submit MS]"
guard arguments.count >= 4, arguments[1] == "--self-test" else {
    report(["error": usage])
    exit(2)
}
var route: [String: Any] = ["read_fd": 0, "write_fd": 1]
var waitBeforeSubmit: UInt32 = 0
var rest = Array(arguments.dropFirst(4))
var seen: Set<String> = []
/// A test's window, at most a minute, in plain digits.
func milliseconds(_ text: String) -> UInt32? {
    guard !text.isEmpty, text.allSatisfy(\.isASCII), text.allSatisfy(\.isNumber),
        let ms = UInt32(text), ms <= 60_000
    else { return nil }
    return ms
}
while let option = rest.first {
    // Each option once.
    guard seen.insert(option).inserted else {
        report(["error": usage])
        exit(2)
    }
    if option == "--ssh", rest.count >= 6, !rest[1...5].contains(where: { $0.hasPrefix("--") }) {
        guard let hostKey = try? String(contentsOfFile: rest[4], encoding: .utf8) else {
            report(["error": "could not read the host key file \(rest[4])"])
            exit(2)
        }
        route = [
            "ssh": [
                "address": rest[1], "user": rest[2], "key_file": rest[3],
                "host_key": hostKey, "command": rest[5],
            ]
        ]
        rest.removeFirst(6)
    } else if option == "--wait-before-submit", rest.count >= 2, let ms = milliseconds(rest[1]) {
        waitBeforeSubmit = ms
        rest.removeFirst(2)
    } else {
        report(["error": usage])
        exit(2)
    }
}
let result = selfTest(
    handle: arguments[2], text: arguments[3], route: route, waitBeforeSubmit: waitBeforeSubmit)
report(result)
// 0 only when the whole self-test ran and the receipt says written.
let state = (result["receipt"] as? [String: Any])?["state"] as? String
exit(result["error"] == nil && state == "written" ? 0 : 1)
