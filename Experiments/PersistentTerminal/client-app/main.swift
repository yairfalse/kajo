// A small Mac app that shows a terminal hosted by kajo-host through Kajo's client core
// and its C binding (docs/platform-boundary.md, step 3 part 3). Shipped nowhere.
//
// It starts no program: whoever launches it hands over a relay's output as its
// standard input and the relay's input as its standard output. Its report goes to
// standard error.
//
//   kajo-client-app --self-test HANDLE TEXT
//
// Observes, takes control, submits TEXT, waits for the receipt and for the screen to
// settle, draws the screen in its native view off screen, releases, and prints one JSON
// report. Exits 0 only if the receipt says written.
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

    init(handle: String, readFD: Int32, writeFD: Int32) throws {
        let request = json(["handle": handle, "read_fd": readFD, "write_fd": writeFD])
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
    private let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)

    override var isFlipped: Bool { true }

    func show(_ screen: [String: Any]) {
        rows = screen["text"] as? [String] ?? []
        sequence = (screen["sequence"] as? NSNumber)?.intValue ?? -1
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

    /// Draws into a bitmap, off screen: the view renders what it holds without a window.
    func render() -> Bool {
        guard let rep = bitmapImageRepForCachingDisplay(in: bounds) else { return false }
        cacheDisplay(in: bounds, to: rep)
        return true
    }
}

func selfTest(handle: String, text: String) throws -> [String: Any] {
    _ = NSApplication.shared
    let session = try Session(handle: handle, readFD: 0, writeFD: 1)
    let view = TerminalView(frame: NSRect(x: 0, y: 0, width: 800, height: 420))
    var roles: [String] = []
    var receipt: [String: Any]?
    /// Reads events, the view always taking the latest screen, until `done` or 10 s.
    func until(_ what: String, _ done: ([String: Any]) -> Bool) throws {
        let end = Date().addingTimeInterval(10)
        while Date() < end {
            let event = session.next(500)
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
    try session.act(["act": "submit", "id": UInt64.random(in: 1...(1 << 53)), "text": text])
    try until("the receipt") { _ in receipt != nil }
    try until("a quiet screen") { event in event["event"] as? String == "none" }
    let drawn = view.render()
    try session.act(["act": "release"])
    try until("release") { _ in roles.last == "observer" }
    return [
        "roles": roles, "receipt": receipt ?? [:], "sequence": view.sequence, "rows": view.rows,
        "drawn": drawn,
    ]
}

func report(_ object: [String: Any]) {
    FileHandle.standardError.write(Data((json(object) + "\n").utf8))
}

let arguments = CommandLine.arguments
guard arguments.count == 4, arguments[1] == "--self-test" else {
    report(["error": "usage: kajo-client-app --self-test HANDLE TEXT"])
    exit(2)
}
do {
    let result = try selfTest(handle: arguments[2], text: arguments[3])
    report(result)
    let state = (result["receipt"] as? [String: Any])?["state"] as? String
    exit(state == "written" ? 0 : 1)
} catch let failure as Failure {
    report(["error": failure.why])
    exit(1)
} catch {
    report(["error": "\(error)"])
    exit(1)
}
