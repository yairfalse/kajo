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
    /// Paints at the scale of the display. A larger screen has cells of another size: see `cell`.
    private(set) var painter: Painter
    /// The most pixels of one screen. A larger one is painted more coarsely, so that a
    /// desktop's window does not take all the memory of a phone, which holds every screen
    /// three times: here, as the painter's rows and in the view.
    private let most: CGFloat
    /// Guarded by `lock`, as the canvas that it painted.
    private var brush: Painter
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

    init(font: CTFont, scale: CGFloat, theme: Theme = Theme(), most: CGFloat = .infinity) {
        painter = Painter(font: font, scale: scale, theme: theme)
        (brush, self.most) = (painter, most)
    }

    /// Paints with this font from now on, also the screen there is.
    func use(_ font: CTFont) {
        lock.lock()
        painter = Painter(font: font, scale: painter.scale, theme: painter.theme)
        // A coarse one from before would have the old font.
        let was = canvas
        (brush, canvas, paintedScreen) = (painter, nil, nil)
        lock.unlock()
        if was != nil, !paintFailed { paintFailed = !paint(screen) }
    }

    /// Pixels per point of the last painted screen.
    var scale: CGFloat {
        lock.lock()
        defer { lock.unlock() }
        return brush.scale
    }

    /// One cell of the last painted screen, in points. A coarse one has other whole pixels.
    var cell: CGSize {
        lock.lock()
        defer { lock.unlock() }
        return brush.cell
    }

    /// The size of the last painted screen, in points, and its scale; nil before the first.
    /// Both at once: the next screen may have another scale.
    var painted: (size: CGSize, scale: CGFloat)? {
        lock.lock()
        defer { lock.unlock() }
        guard let canvas else { return nil }
        let size = CGSize(width: CGFloat(canvas.width) / brush.scale, height: CGFloat(canvas.height) / brush.scale)
        return (size, brush.scale)
    }

    /// The last painted screen, for a view to draw. Taken when drawing, not after each
    /// paint, so a screen that is never displayed costs no copy.
    var image: CGImage? { last?.image }

    private var last: (image: CGImage, scale: CGFloat)? {
        lock.lock()
        defer { lock.unlock() }
        return canvas?.makeImage().map { ($0, brush.scale) }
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
        lock.lock()
        let next = painter.within(most, for: screen, last: brush)
        let size = next.size(of: screen)
        let (w, h) = (Int(size.width * next.scale), Int(size.height * next.scale))
        guard w > 0, h > 0 else {
            lock.unlock()
            return false
        }
        defer {
            lock.unlock()
            changed()
        }
        if canvas?.width != w || canvas?.height != h || next !== brush {
            // Its rows are for another size, and are as large as a screen.
            if next !== brush { brush.forget() }
            brush = next
            paintedScreen = nil
            canvas = CGContext(
                data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0, space: Painter.space,
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            canvas?.scaleBy(x: brush.scale, y: brush.scale)
            canvas?.translateBy(x: 0, y: size.height)
            canvas?.scaleBy(x: 1, y: -1)
        }
        guard let canvas, brush.paint(screen, role: role, in: canvas, over: paintedScreen) else {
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
        guard let (image, scale) = last else { return }
        let size = CGSize(width: CGFloat(image.width) / scale, height: CGFloat(image.height) / scale)
        ctx.saveGState()
        ctx.translateBy(x: margin, y: margin + size.height)
        ctx.scaleBy(x: 1, y: -1)
        ctx.draw(image, in: CGRect(origin: .zero, size: size))
        ctx.restoreGState()
    }
}
