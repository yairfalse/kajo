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
//   … [--images DIR]   (the drawn screen as the controller and as an observer see it:
//                      DIR/{controller,observer}.png, and .rgba: raw rows, top first)
//
// HOST_KEY_FILE holds the pinned host key, as a .pub file; COMMAND runs the relay there.
// The self-test itself, shared with the phone app, is in SelfTest.swift; it exits 0 only
// if it all ran and the receipt says written.
import AppKit
import Foundation

/// The native view: the model's latest painted screen, drawn in an NSView.
final class TerminalView: NSView, TerminalDisplay {
    let model: ScreenModel
    /// Space around the screen, in points.
    static let margin: CGFloat = 6

    init(frame: NSRect, font: CTFont, scale: CGFloat = 2) {
        model = ScreenModel(font: font, scale: scale)
        super.init(frame: frame)
        model.changed = { [weak self] in self?.needsDisplay = true }
    }

    required init?(coder: NSCoder) { nil }

    override var isFlipped: Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        model.draw(in: ctx, bounds: bounds, margin: TerminalView.margin)
    }

    var size: CGSize { bounds.size }

    func render() -> Int {
        guard let rep = bitmapImageRepForCachingDisplay(in: bounds) else { return -1 }
        cacheDisplay(in: bounds, to: rep)
        return ink(rep.cgImage)
    }
}

let font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular) as CTFont
exit(
    runSelfTest(CommandLine.arguments, name: "kajo-client-app", font: font) {
        TerminalView(frame: NSRect(x: 0, y: 0, width: 800, height: 420), font: font)
    })
