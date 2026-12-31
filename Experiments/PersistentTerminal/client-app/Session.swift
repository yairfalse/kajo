// Shared by the interactive apps and the opt-in self-test.
import CoreGraphics
import CoreText
import Foundation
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
            throw Failure(why: "\(reply["error"] ?? reply)", retry: SessionEvent(reply).retry)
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
    private(set) var painter: Painter
    private(set) var screen = Screen()
    private(set) var rows: [String] = []
    private(set) var sequence: Int = -1
    /// What the client may say about the rows: live, ended, last-seen, …
    private(set) var status = ""
    /// Milliseconds each screen took from its JSON to painted pixels, in order: decoding
    /// (`decoded`, measured by the caller), reading and painting. The binding's own
    /// building of the JSON, interleaved with waiting for the host, is not included.
    var measurePaints = false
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

    init(font: CTFont, scale: CGFloat, theme: Theme = Theme()) {
        painter = Painter(font: font, scale: scale, theme: theme)
    }

    /// Paints with this font from now on, also the screen there is.
    func use(_ font: CTFont) {
        painter = Painter(font: font, scale: painter.scale, theme: painter.theme)
        guard paintedScreen != nil, !paintFailed else { return }
        paintedScreen = nil
        paintFailed = !paint(screen)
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
        if measurePaints {
            paints.append(decoded + Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6)
        }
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
