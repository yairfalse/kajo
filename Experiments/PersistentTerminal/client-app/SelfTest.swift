// The self-test both small apps run, the Mac app (main.swift) and the phone app
// (../phone-app/main.swift): Foundation, Core Graphics, Core Text, ImageIO and the binding,
// no AppKit or UIKit, so the same file builds for macOS and iOS. The apps add a native
// view and start it.
//
// It observes, takes control, submits TEXT, waits for the receipt and for the screen to
// settle, draws the screen in the native view off screen, releases, and prints one JSON
// report to standard error: what it drew (rows, runs, cursor, host sequence, and how many
// pixels the drawing changed, against a drawing of the empty view), how long from
// submitting to the first newer screen, painted, and how long painting took, the roles it
// saw and the receipt, with any error beside them. If the connection is cut and the
// receipt says the submission may have been sent, it never sends it again: over SSH it
// reconnects observing and reports that session's role and screen (`reconnected`).
import CoreGraphics
import CoreText
import Foundation
import ImageIO
import KajoClient

struct Failure: Error {
    let why: String
    var retry: Retry = .foreground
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
            throw Failure(why: "open: \(reply["error"] ?? reply)", retry: SessionEvent(reply).retry)
        }
        self.id = id
    }

    func act(_ action: SessionAction) throws {
        let intent = action.request
        let reply = json(intent).withCString { answer(kajo_client_act(id, $0)) }
        if let why = reply["error"] {
            throw Failure(why: "\(intent["act"] ?? "act"): \(why)")
        }
    }

    /// Milliseconds the last answer took to decode from JSON.
    private(set) var decoded: Double = 0

    private var frame: ScreenFrame?

    func next(_ milliseconds: UInt32) -> SessionEvent {
        let p = kajo_client_next_changes(id, milliseconds, frame?.id ?? 0)
        let start = DispatchTime.now().uptimeNanoseconds
        let event = SessionEvent(reading: answer(p), over: frame)
        if let next = event.frame { frame = next }
        decoded = Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6
        return event
    }

    deinit {
        kajo_client_close(id)
    }
}

/// The latest screen and its painting, shared by the Mac and phone views: the painter
/// (Screen.swift) paints each screen when it arrives, as an app would, into a canvas kept
/// between screens; a view takes an image of it when it draws, on its own thread.
final class ScreenModel {
    let painter: Painter
    private(set) var screen = Screen()
    private(set) var rows: [String] = []
    private(set) var sequence: Int = -1
    /// What the client may say about the rows: live, ended, last-seen, …
    private(set) var status = ""
    /// Milliseconds each screen took from its JSON to painted pixels, in order: decoding
    /// (`decoded`, measured by the caller), reading and painting. The binding's own
    /// building of the JSON, interleaved with waiting for the host, is not included.
    private(set) var paints: [Double] = []
    /// Guarded by `lock`: painted on the model's thread, read by a view's.
    private var canvas: CGContext?
    private var paintedScreen: Screen?
    private let lock = NSLock()
    /// Called after each paint, on the painting thread.
    var changed: () -> Void = {}

    private(set) var paintFailed = false
    var role = Role.observer {
        didSet {
            if screen.live && !paintFailed { paintFailed = !paint(screen) }
        }
    }

    /// The last good screen may stay visible, but never with a live cursor.
    func retire() {
        if screen.live {
            screen.live = false
            if !paintFailed { _ = paint(screen) }
        }
        paintFailed = false
    }

    init(font: CTFont, scale: CGFloat) {
        painter = Painter(font: font, scale: scale)
    }

    /// The size of the last painted screen, in points; nil before the first.
    var painted: CGSize? {
        lock.lock()
        defer { lock.unlock() }
        guard let canvas else { return nil }
        return CGSize(width: CGFloat(canvas.width) / painter.scale, height: CGFloat(canvas.height) / painter.scale)
    }

    /// The last painted screen, for a view to draw. Taken when drawing, not after each
    /// paint, so a screen that is never displayed costs no copy.
    var image: CGImage? {
        lock.lock()
        defer { lock.unlock() }
        return canvas?.makeImage()
    }

    func show(_ event: SessionEvent, decoded: Double = 0) -> Bool {
        let start = DispatchTime.now().uptimeNanoseconds
        guard !paintFailed, let frame = event.frame, paint(frame.screen) else {
            paintFailed = true
            return false
        }
        rows = frame.text
        sequence = (event.raw["sequence"] as? NSNumber)?.intValue ?? -1
        status = event.screen.rawValue
        screen = frame.screen
        paints.append(decoded + Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6)
        return true
    }

    private func paint(_ screen: Screen) -> Bool {
        let size = painter.size(of: screen)
        let (w, h) = (Int(size.width * painter.scale), Int(size.height * painter.scale))
        guard w > 0, h > 0 else { return false }
        lock.lock()
        defer {
            lock.unlock()
            changed()
        }
        if canvas?.width != w || canvas?.height != h {
            paintedScreen = nil
            canvas = CGContext(
                data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0, space: Painter.space,
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            canvas?.scaleBy(x: painter.scale, y: painter.scale)
            canvas?.translateBy(x: 0, y: size.height)
            canvas?.scaleBy(x: 1, y: -1)
        }
        guard let canvas, painter.paint(screen, role: role, in: canvas, over: paintedScreen) else {
            // No reader can see the partially overwritten bitmap under this lock.
            self.canvas = nil
            paintedScreen = nil
            return false
        }
        paintedScreen = screen
        return true
    }

    /// Draws the last painted screen into a context whose y axis points down, the ground
    /// around it, with `margin` points of space.
    func draw(in ctx: CGContext, bounds: CGRect, margin: CGFloat) {
        ctx.setFillColor(painter.theme.ground.cg)
        ctx.fill(bounds)
        guard let image else { return }
        let size = CGSize(width: CGFloat(image.width) / painter.scale, height: CGFloat(image.height) / painter.scale)
        ctx.saveGState()
        ctx.translateBy(x: margin, y: margin + size.height)
        ctx.scaleBy(x: 1, y: -1)
        ctx.draw(image, in: CGRect(origin: .zero, size: size))
        ctx.restoreGState()
    }
}

/// A native view of a ScreenModel: an NSView on the Mac, a UIView on the phone. The
/// self-test calls it from its own thread; the phone's view hops to the main thread for
/// UIKit with `DispatchQueue.main.sync`, so it must never be called from the main thread.
protocol TerminalDisplay: AnyObject {
    var model: ScreenModel { get }
    /// Draws the view off screen and counts the pixels that differ from the background
    /// (the corner, where nothing is drawn); -1 if it could not draw.
    func render() -> Int
    /// The view's size in points, once it has taken the last screen.
    var size: CGSize { get }
}

/// Pixels of `image` that differ from its top-left corner; -1 if it cannot be read.
func ink(_ image: CGImage?) -> Int {
    guard let image else { return -1 }
    let (w, h) = (image.width, image.height)
    var pixels = [UInt8](repeating: 0, count: w * h * 4)
    let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
        guard
            let ctx = CGContext(
                data: buffer.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                space: Painter.space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return false }
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
        return true
    }
    guard drawn else { return -1 }
    var count = 0
    for i in stride(from: 0, to: pixels.count, by: 4)
    where pixels[i] != pixels[0] || pixels[i + 1] != pixels[1] || pixels[i + 2] != pixels[2] {
        count += 1
    }
    return count
}

/// Runs the self-test. The report always carries what was learned, the receipt above
/// all: a failure later on (the connection ending, say) adds its error, never hides it.
func selfTest(
    handle: String, text: String, route: [String: Any], waitBeforeSubmit: UInt32, images: String?,
    font: CTFont, display: () -> TerminalDisplay
) -> [String: Any] {
    var result: [String: Any] = [:]
    var roles: [String] = []
    var receipt: [String: Any]?
    var accepted = false
    var timedOut = false
    do {
        // The painter warms up before the connection, as an app would while connecting.
        let shown = display()
        let view = shown.model
        let warm = DispatchTime.now().uptimeNanoseconds
        guard view.painter.warm() else { throw Failure(why: "Could not warm the painter") }
        result["warm_ms"] = rounded(Double(DispatchTime.now().uptimeNanoseconds - warm) / 1e6)
        let session = try Session(handle: handle, route: route)
        let blank = shown.render()
        // Submission to screen: from the request to the first newer screen, painted.
        var submittedAt: (time: UInt64, sequence: Int)?
        /// Reads events, the view always taking the latest screen, until `done` or 10 s;
        /// each wait for an event lasts up to `wait` milliseconds.
        func until(_ what: String, wait: UInt32 = 500, _ done: (SessionEvent) -> Bool) throws {
            let end = Date().addingTimeInterval(10)
            while Date() < end {
                let event = session.next(wait)
                switch event.kind {
                case .screen:
                    guard view.show(event, decoded: session.decoded) else {
                        throw Failure(why: "Could not paint the screen")
                    }
                    if let at = submittedAt, view.sequence > at.sequence {
                        let ms = Double(DispatchTime.now().uptimeNanoseconds - at.time) / 1e6
                        result["submit_to_screen_ms"] = rounded(ms)
                        submittedAt = nil
                    }
                case .role:
                    let role = event.controller ? "controller" : "observer"
                    roles.append(role)
                    view.role = role == "controller" ? .controller : .observer
                    if view.paintFailed { throw Failure(why: "Could not paint the cursor") }
                case .receipt: receipt = event.raw
                case .refused, .disconnected, .failed:
                    throw Failure(why: "waiting for \(what): \(json(event.raw))")
                default: break
                }
                if let why = event.raw["error"] {
                    throw Failure(why: "waiting for \(what): \(why)")
                }
                if done(event) { return }
            }
            // A timeout leaves delivery uncertain but does not signal a cut.
            timedOut = true
            throw Failure(why: "timed out waiting for \(what)")
        }
        try until("the first screen") { _ in !roles.isEmpty && view.sequence >= 0 }
        try session.act(.control)
        try until("control") { _ in roles.last == "controller" }
        // A progress line before the report: a test can hold the connection only once
        // the app has heard it has control.
        report(["progress": "controller"])
        // A test's window to hold the connection between taking control and submitting.
        Thread.sleep(forTimeInterval: Double(waitBeforeSubmit) / 1000)
        // Take every screen already waiting, so none from before the request is timed.
        try until("the screens already waiting", wait: 0) { event in event.kind == .none }
        submittedAt = (DispatchTime.now().uptimeNanoseconds, view.sequence)
        try session.act(.submit(UInt64.random(in: 1...(1 << 53)), text))
        accepted = true
        try until("the receipt") { _ in receipt != nil }
        // Quiet for 1.5 s, as `kajo terminal watch --quiet 1500` waits.
        try until("a quiet screen", wait: 1500) { event in event.kind == .none }
        let ink = shown.render()
        let painter = view.painter
        let size = painter.size(of: view.screen)
        result["drawn"] = [
            "sequence": view.sequence, "rows": view.rows, "ink": ink, "blank_ink": blank,
            "lines": view.screen.lines.map { $0.map(\.json) },
            "cursor": [view.screen.cursorX, view.screen.cursorY],
            "cell": [Int(painter.cell.width * painter.scale), Int(painter.cell.height * painter.scale)],
            "size": [Int(size.width * painter.scale), Int(size.height * painter.scale)],
            "view": [Double(shown.size.width), Double(shown.size.height)],
            "screen_points": [Double(size.width), Double(size.height)],
        ]
        if ink < 0 || blank < 0 {
            throw Failure(why: "the view could not draw")
        }
        if let images {
            for (name, role) in [("controller", Role.controller), ("observer", Role.observer)] {
                try save(painter.image(view.screen, role: role), to: "\(images)/\(name)")
            }
        }
        try session.act(.release)
        try until("release") { _ in roles.last == "observer" }
        result["paint"] = try measure(view)
    } catch let failure as Failure {
        result["error"] = failure.why
    } catch {
        result["error"] = "\(error)"
    }
    let unconfirmed = accepted && receipt == nil
    // Keep local uncertainty distinct: only a binding receipt can prove
    // that a connection cut produced the required submission outcome.
    if unconfirmed { result["delivery"] = "may-have-been-sent" }
    result["roles"] = roles
    result["receipt"] = receipt ?? [:]
    // A submission that may have been sent is never sent again. Over SSH the app can
    // reach the host again itself: it reconnects observing, shows the screen, and stops.
    let lost = (unconfirmed && !timedOut) || receipt.map { SessionEvent($0).receipt } == .uncertain
    if route["ssh"] != nil && lost {
        result["reconnected"] = reconnect(handle: handle, route: route, display: display)
    }
    return result
}

/// Milliseconds to three places.
func rounded(_ ms: Double) -> Double {
    (ms * 1000).rounded() / 1000
}

/// The middle, the 99th percentile and the most, in milliseconds.
func quantiles(_ samples: [Double]) -> [String: Double] {
    let s = samples.sorted()
    guard !s.isEmpty else { return [:] }
    return [
        "p50": rounded(s[s.count / 2]), "p99": rounded(s[min(s.count - 1, s.count * 99 / 100)]),
        "max": rounded(s[s.count - 1]),
    ]
}

/// How fast the painter is, in milliseconds: every screen as it arrived (read and
/// painted); the last screen from nothing; a dense screen, every cell a letter, from
/// nothing; a one-line scroll of that dense screen; and a single edited row.
func measure(_ view: ScreenModel) throws -> [String: Any] {
    let painter = view.painter
    let screen = view.screen
    let size = painter.size(of: screen)
    guard screen.rows > 0, screen.lines.count == screen.rows,
        let ctx = CGContext(
            data: nil, width: Int(size.width * painter.scale), height: Int(size.height * painter.scale),
            bitsPerComponent: 8, bytesPerRow: 0, space: Painter.space,
            bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
    else { throw Failure(why: "No screen to measure") }
    ctx.scaleBy(x: painter.scale, y: painter.scale)
    ctx.translateBy(x: 0, y: size.height)
    ctx.scaleBy(x: 1, y: -1)
    func timed(_ next: Screen, over previous: Screen? = nil) throws -> Double {
        let start = DispatchTime.now().uptimeNanoseconds
        guard painter.paint(next, role: .controller, in: ctx, over: previous) else {
            throw Failure(why: "Incomplete benchmark paint")
        }
        return Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6
    }
    var full: [Double] = []
    for _ in 0..<50 {
        painter.forget()
        full.append(try timed(screen))
    }
    // Every cell a letter, in runs of eight with styles and colours mixed.
    var dense = screen
    let colours: [RGB?] = [nil, RGB(0xEE, 0x52, 0x32), RGB(0x9D, 0xB8, 0x68), RGB(0x6F, 0x95, 0xE0)]
    let letters = "abcdefghijklmnopqrstuvwxyz".unicodeScalars.map(String.init)
    func denseLine(_ y: Int) -> [Run] {
        stride(from: 0, to: screen.columns, by: 8).map { x in
            let text = x == 0 ? String(String(format: "%08d", y).prefix(screen.columns))
                : (x..<min(x + 8, screen.columns)).map { letters[($0 + y) % 26] }.joined()
            return Run(x: x, text: text, flags: (x / 8 + y) % 4, fg: colours[(x / 8 + y) % 4])
        }
    }
    dense.lines = (0..<screen.rows).map(denseLine)
    var heavy: [Double] = []
    for _ in 0..<50 {
        painter.forget()
        heavy.append(try timed(dense))
    }
    // Rebuild every run outside the timer as the native decoder would.
    // Sharing arrays with the prior paint would shortcut row comparisons.
    var scroll: [Double] = []
    var rasterized: Set<Int> = []
    for y in screen.rows..<(screen.rows + 50) {
        let before = dense
        dense.lines = (y - screen.rows + 1...y).map(denseLine)
        scroll.append(try timed(dense, over: before))
        rasterized.insert(painter.painted)
    }
    // Back to the last screen, every row cached, before changing one.
    painter.forget()
    _ = try timed(screen)
    // One changed row, as when a key is typed: a letter added in place to the last row 0.
    var typed = screen
    typed.lines[0] = screen.lines[0] + [Run(x: screen.columns - 1, text: "k")]
    var one: [Double] = []
    var painted: Set<Int> = []
    for i in 0..<200 {
        let (before, after) = i % 2 == 0 ? (screen, typed) : (typed, screen)
        one.append(try timed(after, over: before))
        painted.insert(painter.painted)
    }
    return [
        "updates": view.paints.count, "update_ms": quantiles(view.paints), "full_ms": quantiles(full),
        "dense_ms": quantiles(heavy),
        "scroll_ms": quantiles(scroll), "scroll_painted": rasterized.sorted(),
        "one_row_ms": quantiles(one), "one_row_painted": painted.sorted(),
    ]
}

/// Writes an image twice: PATH.png, and PATH.rgba, its raw RGBA rows, top first.
func save(_ image: CGImage?, to path: String) throws {
    guard let image else { throw Failure(why: "nothing to save") }
    let (w, h) = (image.width, image.height)
    var pixels = [UInt8](repeating: 0, count: w * h * 4)
    let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
        guard
            let ctx = CGContext(
                data: buffer.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                space: Painter.space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return false }
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
        return true
    }
    guard drawn else { throw Failure(why: "could not read the image's pixels") }
    try Data(pixels).write(to: URL(fileURLWithPath: path + ".rgba"))
    let url = URL(fileURLWithPath: path + ".png")
    guard let out = CGImageDestinationCreateWithURL(url as CFURL, "public.png" as CFString, 1, nil) else {
        throw Failure(why: "could not write \(url.path)")
    }
    CGImageDestinationAddImage(out, image, nil)
    guard CGImageDestinationFinalize(out) else { throw Failure(why: "could not write \(url.path)") }
}

/// A fresh session, observing: its role and first screen, or why there is none.
func reconnect(handle: String, route: [String: Any], display: () -> TerminalDisplay) -> [String: Any] {
    do {
        let session = try Session(handle: handle, route: route)
        // A new view, so an app shows the new session, not the one that was cut.
        let view = display().model
        var role: String?
        let end = Date().addingTimeInterval(10)
        while Date() < end, role == nil || view.sequence < 0 {
            let event = session.next(500)
            switch event.kind {
            case .screen:
                guard view.show(event) else { throw Failure(why: "Could not paint the screen") }
            case .role: role = event.controller ? "controller" : "observer"
            case .refused, .disconnected, .failed: return ["error": json(event.raw)]
            default: break
            }
            if let why = event.raw["error"] {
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

/// Parses the arguments, runs the self-test with views from `display` (painting with
/// `font`, the platform's monospaced system font), prints its report and answers the exit
/// code: 0 only when the whole self-test ran and the receipt says written, 1 otherwise, 2
/// for arguments it cannot use.
func runSelfTest(
    _ arguments: [String], name: String, font: CTFont, display: () -> TerminalDisplay
) -> Int32 {
    let usage =
        "usage: \(name) --self-test HANDLE TEXT [--ssh ADDRESS USER KEY_FILE HOST_KEY_FILE COMMAND] [--wait-before-submit MS] [--images DIR] [--hold MS]"
    guard arguments.count >= 4, arguments[1] == "--self-test" else {
        report(["error": usage])
        return 2
    }
    var route: [String: Any] = ["read_fd": 0, "write_fd": 1]
    var waitBeforeSubmit: UInt32 = 0
    var images: String?
    var hold: UInt32 = 0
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
            return 2
        }
        if option == "--ssh", rest.count >= 6, !rest[1...5].contains(where: { $0.hasPrefix("--") }) {
            guard let hostKey = try? String(contentsOfFile: rest[4], encoding: .utf8) else {
                report(["error": "could not read the host key file \(rest[4])"])
                return 2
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
        } else if option == "--images", rest.count >= 2, !rest[1].hasPrefix("--") {
            images = rest[1]
            rest.removeFirst(2)
        } else if option == "--hold", rest.count >= 2, let ms = milliseconds(rest[1]) {
            // How long to stay after the report, so a person or a screenshot can see the
            // view; the report is already written.
            hold = ms
            rest.removeFirst(2)
        } else {
            report(["error": usage])
            return 2
        }
    }
    let result = selfTest(
        handle: arguments[2], text: arguments[3], route: route, waitBeforeSubmit: waitBeforeSubmit,
        images: images, font: font, display: display)
    report(result)
    Thread.sleep(forTimeInterval: Double(hold) / 1000)
    let receipt = SessionEvent(result["receipt"] as? [String: Any] ?? [:])
    return result["error"] == nil && receipt.receipt == .written && !receipt.repeated ? 0 : 1
}
