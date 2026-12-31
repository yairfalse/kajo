import AppKit

/// A web address in the output, and the cells in view that lead to it.
struct PaneLink: Equatable {
    let target: String
    /// The part of the target that says whose site it is, and what comes after it.
    let site, path: String
    let from, to: GridText.Place

    /// From the engine's answer: its number, the address, how much of it is the site, and the
    /// first and the last cell. None if the cell that was asked for leads nowhere.
    init?(_ told: [Any]) {
        guard told.count == 7, let target = told[1] as? String, let site = told[2] as? Int,
              let at = Array(told[3...]) as? [Int] else { return nil }
        self.target = target
        (self.site, path) = (String(target.prefix(site)), String(target.dropFirst(site)))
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
/// link can say anything; this is where it leads. The end of a site's name says whose it is,
/// so of a long one only the beginning is left out, and of the rest only the end.
final class LinkHint: NSView {
    let site = NSTextField(labelWithString: ""), path = NSTextField(labelWithString: "")
    var told: String { site.stringValue + path.stringValue }

    init() {
        super.init(frame: .zero)
        for (part, cut) in [(site, NSLineBreakMode.byTruncatingHead), (path, .byTruncatingTail)] {
            part.drawsBackground = true
            part.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
            part.cell?.usesSingleLineMode = true
            part.lineBreakMode = cut
            // Letters that run from right to left do not turn the address around.
            part.baseWritingDirection = .leftToRight
            addSubview(part)
        }
        isHidden = true
    }
    required init?(coder: NSCoder) { nil }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    /// At the bottom, on the side that the pointer is not on.
    func show(_ link: PaneLink, _ palette: CorePalette, in bounds: NSRect, awayFrom point: NSPoint) {
        (site.stringValue, path.stringValue) = (" \(link.site)", "\(link.path) ")
        let sizes = [site, path].map { part in
            part.textColor = NSColor(rgb: palette.background)
            part.backgroundColor = NSColor(rgb: palette.foreground)
            return part.cell?.cellSize ?? .zero
        }
        let height = ceil(sizes[0].height)
        // Room for at least the sign that something follows the site.
        let rest = min(ceil(sizes[1].width), 3 * height)
        let first = min(ceil(sizes[0].width), max(0, bounds.width - rest))
        site.frame = NSRect(x: 0, y: 0, width: first, height: height)
        path.frame = NSRect(x: first, y: 0, width: min(ceil(sizes[1].width), bounds.width - first), height: height)
        let size = NSSize(width: path.frame.maxX, height: height)
        frame = NSRect(origin: NSPoint(x: 0, y: bounds.maxY - size.height), size: size)
        if frame.insetBy(dx: -24, dy: -24).contains(point) { frame.origin.x = bounds.maxX - size.width }
        // One as wide as the pane goes above the pointer's row.
        if frame.contains(point) { frame.origin.y = 0 }
        isHidden = false
    }
}
