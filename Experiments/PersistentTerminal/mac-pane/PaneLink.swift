import AppKit

/// A web address in the output, and the cells in view that lead to it.
struct PaneLink: Equatable {
    let target: String
    let from, to: GridText.Place

    /// From the engine's answer: its number, the address, and the first and the last cell.
    /// None if the cell that was asked for leads nowhere.
    init?(_ told: [Any]) {
        guard told.count == 6, let target = told[1] as? String, let at = Array(told[2...]) as? [Int] else { return nil }
        self.target = target
        (from, to) = (.init(row: at[0], column: at[1]), .init(row: at[2], column: at[3]))
    }

    func covers(_ at: GridText.Place) -> Bool {
        (from.row, from.column) <= (at.row, at.column) && (at.row, at.column) <= (to.row, to.column)
    }

    /// The cells of each row, on a grid with this many columns.
    func rects(_ columns: Int) -> [NSRect] {
        (from.row...max(from.row, to.row)).map { row in
            let first = row == from.row ? from.column : 0
            let last = row == to.row ? to.column : columns - 1
            return NSRect(x: first, y: row, width: last - first + 1, height: 1)
        }
    }
}

/// Tells in a corner of the pane what a click would open, as a browser does. The text of a
/// link can say anything; this is where it leads.
final class LinkHint: NSTextField {
    init() {
        super.init(frame: .zero)
        isEditable = false
        isSelectable = false
        isBordered = false
        drawsBackground = true
        // Its beginning says whose site it is.
        lineBreakMode = .byTruncatingTail
        cell?.usesSingleLineMode = true
        font = .monospacedSystemFont(ofSize: 11, weight: .regular)
        isHidden = true
    }
    required init?(coder: NSCoder) { nil }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    /// At the bottom, on the side that the pointer is not on.
    func show(_ target: String, _ palette: CorePalette, in bounds: NSRect, awayFrom point: NSPoint) {
        stringValue = " \(target) "
        textColor = NSColor(rgb: palette.background)
        backgroundColor = NSColor(rgb: palette.foreground)
        let size = NSSize(width: min(ceil(cell?.cellSize.width ?? 0), bounds.width), height: ceil(cell?.cellSize.height ?? 0))
        frame = NSRect(origin: NSPoint(x: 0, y: bounds.maxY - size.height), size: size)
        if frame.insetBy(dx: -24, dy: -24).contains(point) { frame.origin.x = bounds.maxX - size.width }
        // One as wide as the pane goes above the pointer's row.
        if frame.contains(point) { frame.origin.y = 0 }
        isHidden = false
    }
}
