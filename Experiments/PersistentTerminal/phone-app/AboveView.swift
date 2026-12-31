import UIKit

/// The part of the rows above the screen that is in view. It lies over the terminal's top
/// edge, as if the screen went on there, and is only as large as what can be seen of it.
final class AboveView: UIView {
    private var painter: Painter
    private var font: CTFont
    private var shown = Screen()
    /// One cell of the screen below. The painter's own can be a little larger or smaller.
    private var cell = CGSize.zero
    /// What stands for a row that is still on its way: never an empty one.
    static let missing = [Run(x: 0, text: "·", fg: RGB(0x6B, 0x66, 0x5C))]

    init(like terminal: Painter, font: CTFont) {
        painter = Painter(font: font, scale: terminal.scale, theme: terminal.theme)
        self.font = font
        super.init(frame: .zero)
        isOpaque = true
        isHidden = true
        isUserInteractionEnabled = false
        contentMode = .redraw
    }

    required init?(coder: NSCoder) { nil }

    func use(_ font: CTFont) {
        self.font = font
        painter = Painter(font: font, scale: painter.scale, theme: painter.theme)
        setNeedsDisplay()
    }

    /// `cell` and `scale` are those of the screen below.
    func show(_ rows: [[Run]?], columns: Int, cell: CGSize, scale: CGFloat) {
        let size = CGSize(width: CGFloat(columns) * cell.width, height: CGFloat(rows.count) * cell.height)
        let fine = Above.scale(scale, for: size)
        if painter.scale != fine {
            painter = Painter(font: font, scale: fine, theme: painter.theme)
            (contentScaleFactor, shown) = (fine, Screen())
        }
        self.cell = cell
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
        let (x, y) = (cell.width / painter.cell.width, cell.height / painter.cell.height)
        ctx.scaleBy(x: x, y: y)
        painter.paint(
            shown, role: .observer, in: ctx,
            redrawing: CGRect(x: 0, y: 0, width: bounds.width / x, height: bounds.height / y))
    }
}
