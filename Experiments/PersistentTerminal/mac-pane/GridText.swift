import AppKit

/// AppKit indexes UTF-16, a terminal indexes cells. Both halves of a wide
/// grapheme select the whole unit, including its combining scalars.
struct GridText {
    let text: String
    private let cells: [[NSRange]]

    init(_ screen: Screen) {
        var value = ""
        var offset = 0
        var rows: [[NSRange]] = []
        var wraps = false
        for runs in screen.lines {
            if !rows.isEmpty && !wraps { value += "\n"; offset += 1 }
            // An exact-width line can end either way. Only the owner knows.
            wraps = runs.first.map { $0.x == 0 && $0.flags & (1 << 15) != 0 } ?? false
            var row: [NSRange] = []
            func append(_ unit: String, _ width: Int) {
                let span = NSRange(location: offset, length: unit.utf16.count)
                row.append(contentsOf: repeatElement(span, count: width))
                value += unit
                offset += span.length
            }
            for run in runs {
                while row.count < run.x { append(" ", 1) }
                if run.flags & 32 != 0 {
                    for _ in 0..<run.columns { append(" ", 1) }
                } else if let span = run.span {
                    append(run.text, span)
                } else {
                    for scalar in run.text.unicodeScalars { append(String(scalar), 1) }
                }
            }
            row.append(NSRange(location: offset, length: 0))
            rows.append(row)
        }
        cells = rows
        text = value
    }

    func cell(_ point: NSPoint, _ size: NSSize) -> NSRange {
        guard !cells.isEmpty else { return NSRange(location: 0, length: 0) }
        let row = cells[max(0, min(cells.count - 1, Int(point.y / size.height)))]
        return row[max(0, min(row.count - 1, Int(point.x / size.width)))]
    }

    func rects(_ selected: NSRange, _ size: NSSize) -> [NSRect] {
        cells.enumerated().compactMap { y, row in
            let hit: (NSRange) -> Bool = { NSIntersectionRange(selected, $0).length > 0 }
            guard let start = row.firstIndex(where: hit), let end = row.lastIndex(where: hit) else { return nil }
            return NSRect(x: CGFloat(start) * size.width, y: CGFloat(y) * size.height,
                          width: CGFloat(end - start + 1) * size.width, height: size.height)
        }
    }
}
