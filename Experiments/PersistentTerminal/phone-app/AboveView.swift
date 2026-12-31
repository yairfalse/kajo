import UIKit

/// The part of the rows above the screen that is in view. It lies over the terminal's top
/// edge, as if the screen went on there, and is only as large as what can be seen of it.
final class AboveView: UIView {
    private var painter: Painter
    private var shown = Screen()
    /// What stands for a row that is still on its way: never an empty one.
    static let missing = [Run(x: 0, text: "·", fg: RGB(0x6B, 0x66, 0x5C))]

    init(like terminal: Painter, font: CTFont) {
        painter = Self.painter(like: terminal, font: font)
        super.init(frame: .zero)
        isOpaque = true
        isHidden = true
        isUserInteractionEnabled = false
        contentMode = .redraw
    }

    required init?(coder: NSCoder) { nil }

    /// One of its own: the terminal's paints on another thread.
    private static func painter(like terminal: Painter, font: CTFont) -> Painter {
        Painter(font: font, scale: terminal.scale, theme: terminal.theme)
    }

    func use(_ font: CTFont) {
        painter = Self.painter(like: painter, font: font)
        setNeedsDisplay()
    }

    func show(_ rows: [[Run]?], columns: Int) {
        var next = Screen()
        (next.rows, next.columns, next.lines) = (rows.count, columns, rows.map { $0 ?? Self.missing })
        guard next != shown else { return }
        shown = next
        setNeedsDisplay()
    }

    var lines: [String] { shown.lines.map { $0.map(\.text).joined() } }

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }
        ctx.setFillColor(painter.theme.ground.cg)
        ctx.fill(bounds)
        painter.paint(shown, role: .observer, in: ctx, redrawing: bounds)
    }
}
